# Configure an application

!!! note "Advanced settings for administrators"
    Most users can skip this section.

Replace `myapp` with the name from `uma diag`. Both files survive updates.

| File | What it controls | When it takes effect |
|---|---|---|
| `/opt/myapp/.env.local` | Application settings such as the port or TLS files | Next service start |
| `/opt/uma/apps/myapp/local.yml` | Update permissions and package index | Next UMA request |

## Override application settings

Keep `/opt/myapp/.env.local` owned by `root` with permissions `0600`.
Set the variables supported by `myapp`:

```dotenv
MYAPP_PORT=8443
MYAPP_CERT=/etc/myapp/cert.pem
MYAPP_KEY=/etc/myapp/key.pem
```

Grant the service account read access to both TLS files, then run
`uma restart myapp`.

systemd loads `generated/.env` first and `.env.local` second. Keep only overrides
in the latter. Remove a line to use the publisher's default again.

!!! warning
    Do not edit generated files or managed systemd units. UMA can overwrite
    your changes during an update.

## Disable in-app updates

Put this in `/opt/uma/apps/myapp/local.yml`:

```yaml
update: false
```

`myapp` can no longer ask UMA to check for or install updates.
Diagnostics and manual updates with `uma up myapp` still work.

To re-enable updates from `myapp`, remove `update` or set it to `true`.

## Choose an update source

UMA selects one index, in this order:

1. The administrator's `sources.pypi` in `local.yml`.
2. The publisher's `sources.pypi` in `uma.yml`.
3. The index used to download the package.

For a local package with neither setting, UMA uses public PyPI for dependencies
but does not register an update index.

If UMA cannot download `uv` from public PyPI, it tries the same version from
[Astral's GitHub releases](https://github.com/astral-sh/uv/releases).
UMA does not do this for private indexes or when a checksum fails.

In `local.yml`, use the mirror's **index URL**:

```yaml
sources:
  pypi: https://mirror.example.org/simple/
```

The file and its directory must belong to root and must not be writable by
group or others. You can prepare the directory before installation with only
`local.yml` in it. For the initial download, still specify the **project URL**:

```bash
uma up pypi:https://mirror.example.org/simple/myapp/
```

If `myapp` is already installed, run `uma up myapp` to review and approve
the change. `myapp` cannot approve it. UMA saves the new index only after
a successful update and never falls back to another index.

## Use a private index

Use HTTPS and the Simple Repository API (HTML or JSON). The `myapp` package
must have a SHA-256 hash and a URL on the same host and port, without redirects
or query parameters. If the server uses an internal CA, add its certificate
to the system trust store.

For HTTP Basic authentication, create
`/opt/uma/.netrc` as root with mode `0600`. Use a read-only token and the
hostname without the port.

!!! warning
    Never put credentials in the URL or manifest.

```text
machine mirror.example.org login reader password READ_ONLY_TOKEN
```

See [curl's `.netrc` documentation](https://everything.curl.dev/usingcurl/netrc.html).

On an isolated network, mirror all prebuilt dependencies and the Linux x86-64
package for `uv==0.13.16`. Install a compatible Python beforehand:
uv's Python downloads and UMA's own updates do not use the package index.
