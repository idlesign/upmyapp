# upmyapp

UMA is a lightweight upstaller for self-hosted Python applications, from web
services to background workers. It runs them as `systemd` services and uses
one command, `uma up`, for both installation and updates.

With [upmyapp_client](https://github.com/idlesign/upmyapp_client), your application
can signal readiness to systemd, show service status in its web interface and
let users request updates without opening a terminal.

## Install UMA

On Linux (x86-64 or ARM64) with glibc and `systemd`, run:

```bash
curl -fsSL https://github.com/idlesign/upmyapp/releases/latest/download/install.sh | sh
```

You can also [build UMA from source](https://github.com/idlesign/upmyapp/blob/main/INSTALL.md#build-from-source).

## [Documentation](https://upmyapp.readthedocs.io/)

- [Users and administrators](https://upmyapp.readthedocs.io/en/latest/users_and_administrators/applications/) — install, configure and troubleshoot applications.
- [Developers](https://upmyapp.readthedocs.io/en/latest/developers/integration/) — add a UMA manifest to your package and define how your services run.
