# Introduction

UMA is a lightweight upstaller for self-hosted applications.

Use `uma up` to install or update a Python web service on your server.

If you develop the service, you can let users install updates directly
from its web interface.

## Install UMA

Tested on Ubuntu 24.04 and 26.04 (x86-64, systemd).

```bash
curl -fsSL https://github.com/idlesign/upmyapp/releases/latest/download/install.sh | sh
```

## Build from source

```bash
cargo build --release --locked
sh install.sh ./target/release/uma
```

## Where to start

- [Install and update applications](010_users_and_administrators/010_applications.md) on your server.
- [Package your application](020_developers/010_integration.md) with a UMA manifest.
