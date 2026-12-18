"""Build UMA for Linux x86-64 and optionally publish it to GitHub."""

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
BINARY = "uma-linux-x86_64"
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

def build_release(version: str, directory: Path) -> list[Path]:
    """Run the tests and package the native Linux executable and installer."""
    target = run_command("rustc", "--print", "host-tuple", capture=True).strip()

    if target != "x86_64-unknown-linux-gnu":
        raise ValueError("Build UMA releases on Linux x86-64 with glibc.")

    flags = ("--locked", "--release", "--target", target, "--target-dir", f"{TARGET_DIR}")
    run_command("cargo", "test", *flags)
    run_command("cargo", "build", *flags, "--bin", "uma")
    binary = shutil.copy(TARGET_DIR / target / "release" / "uma", directory / BINARY)

    reported = run_command(f"{binary}", "--version", capture=True).strip()

    if not re.fullmatch(rf"uma {re.escape(version)}\+[0-9]{{10}}", reported):
        raise ValueError("Expected the Cargo.toml version followed by +YYMMDDHHMM.")

    installer = shutil.copy(ROOT / "install.sh", directory / "install.sh")
    run_command("sh", "-n", f"{installer}")
    checksum = directory / f"{BINARY}.sha256"

    with binary.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()

    checksum.write_text(f"{digest}  {BINARY}\n", encoding="ascii")
    return [binary, checksum, installer]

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
    parser.add_argument("--publish", action="store_true", help="Create the GitHub tag and publish the release.")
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
        logger.error("%s", error)
        return 1

    return 0

if __name__ == "__main__":
    raise SystemExit(main())
