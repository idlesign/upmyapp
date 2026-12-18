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
