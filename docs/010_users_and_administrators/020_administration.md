# Configure an application

!!! note "Advanced settings for administrators"
    Most users can skip this section.

Replace `myapp` with the name from `uma diag`. Both files survive updates.

| File | What it controls | When it takes effect |
|---|---|---|
| `/opt/myapp/.env.local` | Application settings such as the port or TLS files | Next service start |
| `/opt/uma/apps/myapp/local.yml` | Network settings and update policy | `uma configure` for network settings; next request for update policy |

## Network access

Applications that [declare a network](../020_developers/020_manifest.md#network)
default to loopback. For LAN access, use an IP assigned to the server:

```bash
uma configure myapp --set network.bind=192.168.1.15 --set network.port=8443
```

[Trust the UMA CA](#trust-the-uma-ca) on each client, then open
`https://192.168.1.15:8443`.

For a separate name, install `avahi-daemon` and `avahi-utils`, start Avahi
and run:

```bash
uma configure myapp --set network.mdns=true
```

Open `https://myapp.local:8443` on an mDNS-capable client. UMA publishes the
name while `myapp.service` runs and reconnects when Avahi restarts.
With your own name resolution, set `network.hosts='[myapp.local]'` instead.

UMA creates one system account (`uma-mdns`) for all publishers and leaves
Avahi configuration untouched. After updating UMA, run `uma restart myapp`
to use the new publisher template. Use `systemctl edit uma-mdns@.service`
for overrides: UMA replaces the template but keeps drop-ins.

!!! warning "Cookie isolation"
    Ports do not separate cookies. Use distinct names and host-only cookies
    for isolation. To also accept the shared IP, use
    `--set network.hosts='[myapp.local, 192.168.1.15]'`.

Both `uma up` and `uma configure` save overrides to `local.yml`.
Network exposure and changes to `update` via `--set` require terminal confirmation.
You can also edit the file directly:

```yaml
network:
  bind: 192.168.1.15
  port: 8443
  https: auto
  hosts: auto
  mdns: true
```

Run `uma configure myapp` to apply edits without downloading a package
or running update hooks. Stopped services stay stopped.
Remove the `network` section and apply again to restore package defaults.
`https: auto` enables TLS outside loopback, where HTTP is not allowed.
`hosts: auto` selects the app name with mDNS, otherwise the bind IP
(plus `localhost` on loopback).

### Trust the UMA Certificates for apps {#trust-the-uma-ca}

Close your browsers. On a Debian-based client, replace the SSH login and
run this in Bash as your desktop user. It updates system trust, Chrome/Chromium
and all Firefox profiles found in the standard locations.

!!! warning
    Compare the fingerprint with `sudo openssl x509 -in /opt/uma/pki/ca.crt -noout -sha256 -fingerprint`
    on the server console. Never share `/opt/uma/pki/ca.key`.

```bash
(
set -eo pipefail
server=admin@192.168.1.15
ca=$(mktemp)
trap 'rm -f -- "$ca"' EXIT
ssh -t "$server" 'set -C; sudo cat /opt/uma/pki/ca.crt > uma-ca.crt'
ssh "$server" 'cat uma-ca.crt && rm -- uma-ca.crt' | openssl x509 -out "$ca"
openssl x509 -in "$ca" -noout -sha256 -fingerprint
read -rp "Fingerprints match? [y/N] " answer
[[ $answer == y ]] || exit 1

sudo apt install ca-certificates libnss3-tools
sudo install -m 0644 "$ca" /usr/local/share/ca-certificates/uma-ca.crt
sudo update-ca-certificates

chrome="$HOME/.local/share/pki/nssdb"
if [[ -f "$HOME/.pki/nssdb/cert9.db" ]]; then chrome="$HOME/.pki/nssdb"; fi
mkdir -p "$chrome"
for db in "$chrome" "$HOME"/{.mozilla,.config/mozilla}/firefox/* \
          "$HOME"/{snap/firefox/common,.var/app/org.mozilla.firefox}/.mozilla/firefox/*; do
    [[ $db == "$chrome" || -f "$db/cert9.db" ]] || continue
    certutil -A -d "sql:$db" -n "UMA local CA" -t "C,," -i "$ca"
done
)
```

## Override application settings

!!! warning
    Keep `/opt/myapp/.env.local` owned by `root` with permissions `0600`.
    Its values override `generated/.env`. Remove conflicting network variables
    before using `uma configure`.

Set the variables supported by `myapp`:

```dotenv
MYAPP_PORT=8443
MYAPP_CERT=/etc/myapp/cert.pem
MYAPP_KEY=/etc/myapp/key.pem
```

Grant the service account read access to both TLS files, then run
`uma restart myapp`.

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

Without either setting, GitHub builds keep the approved index. A first
install from GitHub or a local wheel uses public PyPI for dependencies
but registers no update index. GitHub build tools always use public PyPI.

If UMA cannot download `uv` from public PyPI, it tries the same version from
[Astral's GitHub releases](https://github.com/astral-sh/uv/releases).
UMA does not do this for private indexes or when a checksum fails.

In `local.yml`, use the mirror's **index URL**:

```yaml
sources:
  pypi: https://mirror.example.org/simple/
```

!!! warning
    `local.yml` and its directory must belong to `root` and must not be writable
    by group or others.

You can prepare the directory before installation with only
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

On an isolated network, mirror all prebuilt dependencies and the Linux wheel
for `uv==0.13.16` matching the host (`x86_64` or `aarch64`). Install a compatible Python beforehand:
uv's Python downloads and UMA's own updates do not use the package index.
