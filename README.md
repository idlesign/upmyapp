# upmyapp

## Description

UMA is a lightweight upstaller for self-hosted applications.

It's designed for Python web services (e.g. on a local network server),
but you can use it for other applications too.

UMA installs Python applications as `systemd` services on Ubuntu (x86-64 or ARM64).

Use `uma up` to install or update an application. An application can also
request its own update through its web interface.

With [upmyapp_client](https://github.com/idlesign/upmyapp_client), Python applications
can check service status, request updates and signal readiness to systemd.

## Install

```bash
curl -fsSL https://github.com/idlesign/upmyapp/releases/latest/download/install.sh | sh
```

You can also [build UMA from source](https://upmyapp.readthedocs.io/en/latest/#build-from-source).

## Documentation

[UMA on Read the Docs](https://upmyapp.readthedocs.io/)

- [Users and administrators](https://upmyapp.readthedocs.io/en/latest/users_and_administrators/applications/) — install, configure and troubleshoot applications.
- [Developers](https://upmyapp.readthedocs.io/en/latest/developers/integration/) — add a UMA manifest to your package and offer in-app updates.
