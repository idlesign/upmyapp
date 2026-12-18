# upmyapp

## Description

UMA is a lightweight upstaller for self-hosted applications.

It's designed for Python web services (e.g. on a local network server),
but you can use it for other applications too.

UMA installs Python applications as `systemd` services on Ubuntu x86-64.

Use `uma up` to install or update an application. An application can also
request its own update through its web interface.

## Install

```bash
curl -fsSL https://github.com/idlesign/upmyapp/releases/latest/download/install.sh | sh
```

You can also [build UMA from source](https://github.com/idlesign/upmyapp/blob/HEAD/docs/index.md#build-from-source).

## Documentation

[Read the documentation](https://upmyapp.readthedocs.io/)

- [Users and administrators](https://github.com/idlesign/upmyapp/blob/HEAD/docs/010_users_and_administrators/010_applications.md) — install, configure and troubleshoot applications.
- [Developers](https://github.com/idlesign/upmyapp/blob/HEAD/docs/020_developers/010_integration.md) — add a UMA manifest to your package and offer in-app updates.
