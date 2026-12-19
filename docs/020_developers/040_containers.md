# Test in Docker

To test your own package, see [Package your application](010_integration.md#4-try-an-installation-and-an-update).

Run all scenarios on Ubuntu 24.04 and 26.04:

```bash
tests/containers/run.sh
```

To run selected scenarios on one release:

```bash
UBUNTU_VERSION=26.04 tests/containers/run.sh sources index
```

| Scenario | What it checks |
|---|---|
| `self_update` | Report both UMA versions and keep the installed binary if the candidate cannot report its version. |
| `uv` | Fall back to GitHub for uv only if the public PyPI download fails. |
| `lifecycle` | Cancel, install, update, reject a downgrade and remove the application and UMA. |
| `approval` | Interrupt either installation prompt and check that no application files or registry entries remain. |
| `restore` | Restore data, settings and secrets before bootstrap and reject restores on updates. |
| `network` | Apply settings offline, renew certificates and roll back failed restarts. |
| `mdns` | Publish a name with Avahi, reconnect after a restart and roll back a simulated name conflict. |
| `mdns_failure` | Diagnose a publisher failure during initial installation. |
| `services` | Stop, start and restart services and their triggers. |
| `recovery` | Fail before stopping services and after modifying shared data. |
| `api` | Check rejection codes, disable updates and preserve a stopped service. |
| `sources` | Override the manifest, preserve settings on cancellation and confirm a source change. |
| `github` | Build as an unprivileged user, override a locked dependency and replace a same-version build. |
| `index` | Select an exact version or the latest release over HTTPS and reject unapproved source changes and downgrades. |
| `index_auth` | Distinguish a corrupted package, a missing download and an inaccessible private index. |

Each scenario boots Ubuntu with systemd in a fresh Docker container using
QEMU. Allow 2 GB of RAM. Only the image build needs network access.

On GitHub, open [Container tests](https://github.com/idlesign/upmyapp/actions/workflows/containers.yml)
and select **Run workflow**.
