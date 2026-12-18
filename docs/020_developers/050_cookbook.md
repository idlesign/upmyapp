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

install_app() {
    target="pypi:$app"
    if [ -e "/opt/$app" ]; then
        target="$app"
    fi

    # Keep the terminal available for confirmation and setup when using curl | sh.
    if [ ! -t 0 ]; then
        exec </dev/tty
    fi

    PATH="$PATH:/usr/local/bin"
    if ! command -v uma >/dev/null; then
        install_uma
    fi
    exec uma up "$target"
}

install_app
```

Give your users one command to install and update `myapp`:

```bash
curl -fsSL https://raw.githubusercontent.com/your-org/myapp/HEAD/install.sh | sh
```

The script installs UMA if needed. Updates use the application's configured source.
