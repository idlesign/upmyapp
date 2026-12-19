# Cookbook

## Install your application with one command

Save this as `install.sh` in your repository. Set `app` to the name used
in both `uma.yml` and PyPI.

```sh
#!/bin/sh
set -eu

app="myapp"

install_uma() (
    installer=$(mktemp)
    trap 'rm -f -- "$installer"' EXIT
    trap 'exit 1' HUP INT TERM
    curl -qfsSL --proto "=https" --proto-redir "=https" -o "$installer" \
        https://github.com/idlesign/upmyapp/releases/latest/download/install.sh
    sh "$installer"
)

check_settings() {
    while [ "$#" -gt 0 ]; do
        if [ "$1" != "--set" ] || [ "$#" -lt 2 ] || [ "${2#*=}" = "$2" ]; then
            printf "Expected --set key=value\n" >&2
            exit 1
        fi
        shift 2
    done
}

install_app() {
    case "${1-}" in
        -h|--help)
            printf "Usage: install.sh [--set key=value ...]\nInstall UMA if needed, then install or update %s.\n" "$app"
            exit 0
            ;;
    esac
    check_settings "$@"

    target="pypi:$app"
    if [ -e "/opt/$app" ]; then
        target="$app"
    fi

    # With curl | sh, UMA still needs the terminal for approval and account setup.
    if [ ! -t 0 ]; then
        exec </dev/tty
    fi

    PATH="$PATH:/usr/local/bin"
    if ! command -v uma >/dev/null; then
        install_uma
    fi
    exec uma up "$target" "$@"
}

install_app "$@"
```

Give your users one command to install and update `myapp`:

```bash
curl -fsSL https://raw.githubusercontent.com/your-org/myapp/HEAD/install.sh | sh
```

The script installs UMA if needed. Updates use the application's configured source.

For packages with [network settings](020_manifest.md#network), pass overrides
after `sh -s --`:

```bash
curl -fsSL https://raw.githubusercontent.com/your-org/myapp/HEAD/install.sh | sh -s -- --set network.port=8080
```
