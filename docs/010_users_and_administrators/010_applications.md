# Install and update applications

The package must include a [UMA manifest](../020_developers/010_integration.md).

## Install an application

| What you have | Command |
|---|---|
| A local package | `uma up ./myapp-1.0-py3-none-any.whl` |
| A public PyPI package | `uma up pypi:myapp` |
| A specific version | `uma up pypi:myapp==1.0` |
| A private project URL | `uma up pypi:https://packages.example.org/simple/myapp/` |

!!! warning
    Custom units can run privileged commands. Only approve files from a
    publisher you trust.

    If you use a directory service, make sure it is reachable before installing.
    Otherwise a new local service account could hide a directory account with the same name.

Review the package origin, update source and system files before answering
`y`. If your session ends while UMA is waiting for confirmation,
repeat the full command in an interactive terminal once the previous process exits.

To set a port during installation, use
`uma up pypi:myapp --set network.port=8080`.
See [Network access](020_administration.md#network-access) for LAN access and HTTPS.

## Restore a backup on a new installation

For a backup containing `state/`, `generated/` and optionally `.env.local`, run:

```bash
uma up pypi:myapp --restore /var/backups/myapp
```

For a partial restore or a different layout, replace `--restore` with any
combination of these options:

```bash
uma up pypi:myapp \
    --restore-state /var/backups/myapp/state \
    --restore-env /var/backups/myapp/.env.local \
    --restore-generated /var/backups/myapp/generated
```

Before `bootstrap`, UMA copies the data to `state/` under the new service
account and restores `.env.local`. From `generated/`, UMA restores only
secrets declared by the current package. It creates missing secrets, renders
`.env` and issues fresh TLS certificates. The backup stays unchanged.

!!! warning
    Use a trusted snapshot. Check paths and database connections before installation.

    - The source `state` directory can retain its original owner. Everything inside
      must belong to that owner or `root`.
    - `.env.local`, `generated/`, its secrets and all parent directories must
      belong to `root`. Keep secrets at mode `0640` or `0600`.
    - Neither files nor directories may be writable by group or others.
      Links, special files and nested mounts are not supported.

## Check the installation

- `uma diag` lists installed applications.
- `uma diag myapp` shows the installed version, last update and service status.

## Update an application

Back up `state/`, `generated/` and `.env.local` (if present) from `/opt/myapp/`,
along with any data `myapp` stores elsewhere.

Some applications let you install updates through their web interface.
To update from the terminal, use the **application name**:

```bash
uma up myapp
```

If `uma diag myapp` shows `"source_url": null`, supply a newer package instead:

```bash
uma up ./myapp-1.1-py3-none-any.whl
```

`uma up myapp` checks the index first. If the installed version is current
and the source hasn't changed, UMA skips the wheel download but still
applies settings. Downgrades are rejected.

The current step appears on one line in a terminal. When redirected,
progress goes to standard error, one line per step. The final message on
standard output shows the old and new versions or tells you that only
settings changed or that the application is already up to date.

If the update fails, see [Troubleshoot an update](030_troubleshooting.md).

## Test a GitHub revision

```bash
uma up gh:owner/myapp
uma up gh:owner/myapp@feature/example --with gh:owner/mylib@main
```

!!! warning
    Use only trusted public repositories. Installed services may run as root.

Append `@branch`, `@tag` or `@commit` to override the default branch.
Repeat `--with` for dependencies. Each repository needs a root `pyproject.toml`.

Changing any commit listed in `uma diag myapp` under `revisions` triggers
a reinstall. Run `uma up myapp` to return to the configured index, even
at the same version.

## Stop, start or restart an application

```bash
uma stop myapp
uma start myapp
uma restart myapp
```

These commands apply to all components of `myapp`.
For scheduled or event-driven jobs, UMA starts the timer, path or socket
instead of running the job immediately.

## Remove an application

!!! warning
    After confirmation, `uma down myapp` removes the services, system account
    and configuration for `myapp`, including all data in `/opt/myapp/`.
    Save backups outside that directory.

## Maintain UMA

- `uma self-update` updates UMA and shows the previous and new versions. Installed applications are unchanged.
- `uma self-remove` requires an empty application registry. It deletes UMA,
  its managed Python installations, uv and the local certificate authority.
