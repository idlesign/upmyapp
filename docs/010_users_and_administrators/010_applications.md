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

Review the package origin, update source and system files before answering
`y`.

## Restore a backup on a new installation

Use either option or both on a new installation:

```bash
uma up pypi:myapp \
    --restore-state /var/backups/myapp/state \
    --restore-env /var/backups/myapp/.env.local
```

Before `bootstrap`, UMA copies the directory contents into `/opt/myapp/state/`
and the settings file to `/opt/myapp/.env.local`. UMA assigns the copied data
to the new service account and leaves the originals untouched.

!!! warning
    Use a trusted snapshot. Check paths and database connections before installation.

    - The source `state` directory can retain its original owner. Everything inside
      must belong to that owner or `root`.
    - The settings file and all parent directories of both sources must belong to `root`.
    - Neither files nor directories may be writable by group or others.
      Links, special files and nested mounts are not supported.

## Check the installation

- `uma diag` lists installed applications.
- `uma diag myapp` shows the installed version, last update and service status.

## Update an application

Back up `/opt/myapp/state/` and any data `myapp` stores elsewhere.

Some applications let you install updates through their web interface.
To update from the terminal, use the **application name**:

```bash
uma up myapp
```

If `uma diag myapp` shows `"source_url": null`, supply a newer package instead:

```bash
uma up ./myapp-1.1-py3-none-any.whl
```

UMA skips the installed version and rejects downgrades.

If the update fails, see [Troubleshoot an update](030_troubleshooting.md).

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

- `uma self-update` updates UMA without changing installed applications.
- `uma self-remove` requires an empty application registry. It deletes UMA,
  its managed Python installations, uv and the local certificate authority.
