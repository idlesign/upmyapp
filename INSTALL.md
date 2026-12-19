# Install UMA

UMA runs on x86-64 or ARM64 Linux with glibc and systemd. The installer
requires curl, OpenSSL and coreutils. On Raspberry Pi, use a 64-bit OS.

For a fresh installation, let the installer select the latest binary for your machine:

```bash
curl -fsSL https://github.com/idlesign/upmyapp/releases/latest/download/install.sh | sh
```

If UMA is already installed, run `uma self-update` instead.

## Build from source

Install Rust 1.90 or later with Cargo via [rustup](https://rustup.rs/).
On Debian or Ubuntu, install the native build tools:

```bash
sudo apt install build-essential
```

From the [repository](https://github.com/idlesign/upmyapp) root, build UMA
for the current machine and install the local binary:

```bash
cargo build --release --locked
sh install.sh ./target/release/uma
```

## Build for both x86-64 and ARM64

The release script also requires Python 3.11 or later and a cross-compiler.
On Debian or Ubuntu, run the setup for your **build machine** once.
To see these commands in the terminal, run `python3 release.py --help`.

### On an x86-64 host

```bash
sudo apt install python3 gcc-aarch64-linux-gnu libc6-dev-arm64-cross
rustup target add aarch64-unknown-linux-gnu
```

### On an ARM64 host

```bash
sudo apt install python3 gcc-x86-64-linux-gnu libc6-dev-amd64-cross
rustup target add x86_64-unknown-linux-gnu
```

### Build locally

```bash
python3 release.py
```

This runs the native tests and writes both binaries, their SHA-256 checksums
and `install.sh` to `target/dist/`. It does not publish anything.

Only maintainers publishing with `python3 release.py --publish` need a clean
Git checkout and an authenticated GitHub CLI (`gh`).
