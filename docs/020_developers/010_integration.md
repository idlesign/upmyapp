# Package your application

The `myapp` package provides a web service started by `myapp serve`.

## 1. Add a manifest

Place `uma/` next to `pyproject.toml`:

```text
pyproject.toml
src/myapp/cli.py
uma/uma.yml
```

`uma/uma.yml`:

```yaml
name: myapp
components:
  myapp:
    cmd: serve
    exec: true
```

UMA creates `myapp.service` and runs `myapp serve` as the system user
`myapp`. Use `exec: true` if your process does not signal readiness to
systemd. Otherwise omit it and [send `READY=1`](020_manifest.md#service-readiness).

Keep the process in the foreground. Store persistent data in
`/opt/myapp/state/`, not in the release directory. To pass this location
to `myapp`, add `uma/env.template`:

```dotenv
MYAPP_DATA={{ state_dir }}
MYAPP_PORT=8000
```

## 2. Include the files in the package

Hatchling configuration in `pyproject.toml`:

```toml
[project.scripts]
myapp = "myapp.cli:main"

[tool.hatch.build.targets.wheel]
packages = ["src/myapp"]

[tool.hatch.build.targets.wheel.extra-metadata]
"uma" = "uma"
# "uv.lock" = "uma/uv.lock"
```

!!! tip "Pin runtime dependencies"
    Uncomment the last line to copy the root `uv.lock` (revision 5 or later)
    into the wheel’s `.dist-info/extra_metadata/uma/`. No build hook is needed.
    For [GitHub builds](../010_users_and_administrators/010_applications.md#test-a-github-revision),
    UMA reads the root file directly. If both copies exist, they must match.

Include `uma/` and any mapped `uv.lock` in source distributions. Set
`project.requires-python` and ensure runtime dependencies have prebuilt wheels.

## 3. Check the result

```bash
uma validate ./uma/uma.yml
uv build --wheel
uma validate ./dist/myapp-1.0-py3-none-any.whl
```

Both checks run offline without sudo. The second also checks the packaged
resources. For this example, the package must contain:

```text
myapp-1.0.dist-info/extra_metadata/uma/uma.yml
myapp-1.0.dist-info/extra_metadata/uma/env.template
```

## 4. Try an installation and an update

On a test server with [UMA](../index.md#install-uma):

```bash
uma up ./dist/myapp-1.0-py3-none-any.whl
uma diag myapp
```

Repeat with a newer package. Verify that `myapp.service` starts and the
application data survives the update.

For updates from a package index after a local installation, set `sources`
in `uma.yml`:

```yaml
sources:
  pypi: https://packages.example.org/simple/
```

Publish the new package to that index. The administrator can
[override the source](../010_users_and_administrators/020_administration.md#choose-an-update-source).
To offer an update button, use the [local API](030_api.md).
For a one-command installation, see the [Cookbook](050_cookbook.md).
