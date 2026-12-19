"""Build UMA locally for Linux x86-64 and ARM64 in target/dist/.

Requires Python 3.11+ and Rust 1.90+ with Cargo (https://rustup.rs/).
On Debian or Ubuntu, run the setup for your build machine once:

  x86-64 host:
    sudo apt install build-essential python3 gcc-aarch64-linux-gnu libc6-dev-arm64-cross
    rustup target add aarch64-unknown-linux-gnu

  ARM64 host:
    sudo apt install build-essential python3 gcc-x86-64-linux-gnu libc6-dev-amd64-cross
    rustup target add x86_64-unknown-linux-gnu

Only --publish requires a clean Git checkout and an authenticated GitHub CLI (gh).
"""

import argparse
import hashlib
import logging
import os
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

def run_command(*args: str, capture: bool = False, env: dict[str, str] | None = None) -> str:
    """Run a command from the project root."""
    result = subprocess.run(args, cwd=ROOT, check=True, text=True, env=env, stdout=subprocess.PIPE if capture else None)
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
    """Test on the host, then build and package both architectures locally."""
    host = run_command("rustc", "--print", "host-tuple", capture=True).strip()
    targets = {arch: f"{arch}-unknown-linux-gnu" for arch in ELF_MACHINES}

    if host not in targets.values():
        raise ValueError("Build UMA releases on Linux x86-64 or ARM64 with glibc.")

    cross_arch = next(arch for arch, target in targets.items() if target != host)
    cross = targets[cross_arch]
    env = os.environ.copy()
    linker = env.setdefault(f"CARGO_TARGET_{cross.upper().replace('-', '_')}_LINKER", f"{cross_arch}-linux-gnu-gcc")

    if not shutil.which(linker):
        raise ValueError(f"Missing cross-linker {linker}. Install gcc-{cross_arch.replace('_', '-')}-linux-gnu.")

    flags = ("--locked", "--release", "--target-dir", f"{TARGET_DIR}")
    run_command("cargo", "test", *flags, "--target", host)
    run_command("cargo", "build", *flags, "--bin", "uma", "--target", host, "--target", cross, env=env)
    assets = []

    for arch, target in targets.items():
        binary = shutil.copy(TARGET_DIR / target / "release" / "uma", directory / f"uma-linux-{arch}")

        with binary.open("rb") as stream:
            header = stream.read(64)

        if (len(header) != 64 or not header.startswith(b"\x7fELF\x02\x01\x01")
                or int.from_bytes(header[16:18], "little") not in (2, 3)
                or int.from_bytes(header[18:20], "little") != ELF_MACHINES[arch]):
            raise ValueError(f"Expected a Linux {arch} executable.")

        if target == host:
            reported = run_command(f"{binary}", "--version", capture=True).strip()

            if not re.fullmatch(rf"uma {re.escape(version)}\+[0-9]{{10}}", reported):
                raise ValueError("Expected the Cargo.toml version followed by +YYMMDDHHMM.")

        checksum = binary.with_suffix(".sha256")
        checksum.write_text(get_checksum(binary), encoding="ascii")
        assets.extend([binary, checksum])

    installer = shutil.copy(ROOT / "install.sh", directory / "install.sh")
    run_command("sh", "-n", f"{installer}")
    return [*assets, installer]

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
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter, allow_abbrev=False,
    )
    parser.add_argument("--publish", action="store_true", help="Tag HEAD and publish both local builds to GitHub.")
    options = parser.parse_args()
    logging.basicConfig(format="%(levelname)s: %(message)s")

    try:
        commit = get_clean_commit() if options.publish else None
        version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]

        if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
            raise ValueError("Expected an X.Y.Z version in Cargo.toml.")

        OUTPUT.mkdir(parents=True, exist_ok=True)

        with TemporaryDirectory(dir=OUTPUT) as directory:
            assets = build_release(version, Path(directory))

            if commit is None:

                for asset in assets:
                    print(asset.replace(OUTPUT / asset.name))

                return 0

            if get_clean_commit() != commit:
                raise ValueError("HEAD changed during the build. Publication cancelled.")

            publish_release(assets, version=version, commit=commit)

    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        logger.error("%s\nFor setup instructions, see INSTALL.md or run 'python3 release.py --help'.", error)
        return 1

    return 0

if __name__ == "__main__":
    raise SystemExit(main())
