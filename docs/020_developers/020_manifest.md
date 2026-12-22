# Manifest reference

`uma/uma.yml` requires `name` and at least one component. UMA installs all
components together.

```yaml
name: myapp
uma_required: "0.1.0"
components:
  myapp:
    cmd: serve
  worker:
    cmd: [myapp, worker, --queue, daily]
    exec: true
bootstrap: true
update:
  check: validate
  after: [myapp, migrate, --no-input]
```

Choose a stable application name. It becomes the service account and the
directory under `/opt`. Names must start with a lowercase ASCII letter
and contain at most 31 lowercase letters, digits, hyphens or underscores.
`root`, `uma` and the prefix `uma-` are reserved.

Set `uma_required` only if `myapp` needs a minimum UMA version.
For example, `"0.1.0"` allows UMA 0.1.0 or later, regardless of build date.

## Commands

With `true`, UMA runs the application with the hook name as its argument.
Only `update.before` and `update.after` add the `update-` prefix.

| Declaration | Command or result |
|---|---|
| `cmd: serve` under `myapp` | `myapp serve` |
| `cmd: [myapp, worker, --queue, daily]` | `myapp worker --queue daily` |
| `bootstrap: true` | `myapp bootstrap` |
| `check: true` under `update` | `myapp check` |
| `before: true` under `update` | `myapp update-before` |
| `after: true` under `update` | `myapp update-after` |
| `check: validate` under `update` | `myapp validate` |
| `uninstall: true` | `myapp uninstall` |

A string is **one argument**, not a shell command. The executable defaults
to the component name for `cmd` and the application name for hooks. Use a
list of strings for a complete command, including the executable. UMA looks
it up in the release's `bin/` directory. Only hooks accept `true`.

!!! tip "Service isolation"
    Services generated from `cmd` run as `myapp` user/group with a private `/dev` and
    can create only Unix, IPv4 and IPv6 sockets. Use a
    [custom unit](#custom-systemd-units) if you need hardware access, other
    socket families, new namespaces or real-time scheduling.

## Service readiness

UMA generates `myapp.service` for the main component and
`myapp-worker.service` for the worker. By default systemd waits for a
readiness notification (`Type=notify`). Send it from the main process
**after** initialization and binding the listening socket.

!!! tip "Python client"
    [`uma.systemd_notify_ready()`](https://upmyapp-client.readthedocs.io/)
    sends `READY=1` for you.

To send the notification directly:

```python
import os
import socket

def notify_ready() -> None:
    address = os.environ.get("NOTIFY_SOCKET")

    if not address:
        return

    if address.startswith("@"):
        address = "\\0" + address[1:]

    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as notifier:
        notifier.sendto(b"READY=1", address)
```

With `exec: true`, systemd starts the program without waiting for `READY=1`.
Use `NOTIFY_SOCKET` for systemd and `UMA_SOCKET` for [updates](030_api.md).

## Lifecycle hooks

UMA runs hooks as the system user `myapp` and loads the environment files for `myapp`.
Return a nonzero exit code to report failure.

| Hook | When it runs |
|---|---|
| `bootstrap` | Once on first installation, after [restoring any backup](../010_users_and_administrators/010_applications.md#restore-a-backup-on-a-new-installation) and before services start. Can prompt in a terminal. |
| `update.check` | From the new release while old services still run. Validate without changing shared data. |
| `update.before` | From the new release after services stop, before switching `current`. |
| `update.after` | After switching `current`, before restarting services. Run migrations here. |
| `uninstall` | After services stop, before UMA removes `myapp`. |

Before a migration, stop any database writers not managed by UMA.
After a hook changes data, [manual recovery](../010_users_and_administrators/030_troubleshooting.md#manual-recovery)
may be necessary. UMA removes the old release after a successful update.

## Network

Omit `network` to manage networking yourself. Use `network: {}` for
`127.0.0.1:8000` with automatic HTTPS, or set a different default port:

```yaml
network:
  port: 8080
```

Only administrators can [enable LAN access](../010_users_and_administrators/020_administration.md#network-access).
Map the settings to your application's variables in `uma/env.template`:

```dotenv
MYAPP_HOST={{ network.bind }}
MYAPP_PORT={{ network.port }}
MYAPP_ALLOWED_HOSTS={{ network.hosts }}
MYAPP_CERT={{ network.cert }}
MYAPP_KEY={{ network.key }}
```

The application must enforce the bind address and comma-separated host list.
`{{ network.https }}` is `true` or `false`; certificate and key paths are empty
for HTTP. mDNS requires a DNS-compatible application name and a matching
`myapp.service`. UMA saves the template alongside `uma.yml` for offline configuration.

## Environment and generated files

Add a top-level `generate` block to request a secret or a TLS certificate:

```yaml
generate:
  token:
    type: secret
  tls:
    type: certificate
    hosts: [localhost, 127.0.0.1]
```

Reference them in `uma/env.template`:

```dotenv
MYAPP_TOKEN_FILE={{ token.path }}
MYAPP_CERT={{ tls.cert }}
MYAPP_KEY={{ tls.key }}
```

- `{{ token }}` inserts the value instead of the path. Secret length defaults
  to 64 characters; set `length` between 32 and 4096.
- `hosts: auto` uses localhost, loopback and detected host addresses. UMA signs
  certificates with its local CA.
- Explicit hosts are limited to local IPs, `localhost` and `myapp.local`.
- UMA reuses secrets and certificates. It replaces 365-day certificates when
  names or IPs change or fewer than 30 days remain. One daily systemd timer
  checks all applications.

All components share one environment. Administrators can
[override individual values](../010_users_and_administrators/020_administration.md#override-application-settings).

!!! warning
    Never ship real credentials in a package. To let clients
    [trust the UMA CA](../010_users_and_administrators/020_administration.md#trust-the-uma-ca),
    distribute only `/opt/uma/pki/ca.crt`, never the CA's private key.

## Custom systemd units

To supply your own unit file, replace `cmd` with `service`:

```yaml
components:
  worker:
    service: myapp-worker
```

This requires `uma/services/myapp-worker.service`. UMA also installs files
with the same base name ending in `.timer`, `.socket` or `.path`.
`worker: {}` uses the base name `worker`.

```ini
[Service]
Type=exec
User={{ user }}
WorkingDirectory={{ app_dir }}
ExecStart={{ bin_dir }}/myapp worker
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

!!! warning
    Set `User` explicitly. Otherwise, a system service runs as root by default.

UMA adds the environment files and `UMA_SOCKET` to service units.
Use `{{ bin_dir }}` for the stable path to the active release's executables.
Other placeholders include `app`, `state_dir`, `generated_dir`, `run_dir` and
`component` (units only). Secret values are not available in unit templates.

UMA also installs `uma/autostart/*.desktop` in `/etc/xdg/autostart/`,
`uma/logrotate/` files in `/etc/logrotate.d/` and `uma/icons/` under
`/usr/share/icons/`. Changes to managed system files require CLI approval.
