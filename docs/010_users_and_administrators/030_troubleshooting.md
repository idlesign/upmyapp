# Troubleshoot installation and updates

Run `uma diag myapp`. In `operations`, find the latest `install`, `update` or `update_check`.
Check its `status`, `stage`, [`result.error`](../020_developers/030_api.md#failure-codes)
and `result.msg`.

For a startup failure, check `units` for the application and its mDNS publisher
(`uma-mdns@myapp.service`), even if installation did not finish. Unlike the
operation history, `state`, `error` and `msg` reflect the current systemd status.

!!! warning
    For failed units, the CLI includes up to five journal messages from that
    invocation in `logs` (256 characters each). Review them before sharing:
    application logs may contain sensitive data. UMA does not store them or
    send them to applications.

## Why can't I update `myapp` from its web interface?

Check `restrictions.update` in `uma diag myapp`. An empty list means UMA
allows update requests.

| Restriction | What to do |
|---|---|
| `operation_recovery_required` | Follow the [manual recovery procedure](#manual-recovery). |
| `operation_in_progress` | Wait for the current operation to finish. |
| `update_invalid_policy` | Check `local.yml`, its permissions and the installed manifest. |
| `update_approval_required` | Review the new index and confirm it with `uma up myapp`. |
| `source_not_configured` | Supply a newer package or [configure an index](020_administration.md#choose-an-update-source). |
| `update_disabled` | Check `update: false` in `local.yml`. |

## What failed?

- **`uma_version_mismatch`:** run `uma self-update`, then retry the update for `myapp`.
- **Download:** check `source_url`, TLS trust, read access and package availability.
  UMA does not try a different repository on failure.
- **Administrative approval required:** inspect the proposed source or system
  files in the terminal with `uma up myapp`. Decline unexpected changes.
- **Service startup:** inspect `units`. For a generated `Type=notify` service,
  check that `myapp` [signals readiness](../020_developers/020_manifest.md#service-readiness).

## Manual recovery

!!! warning
    Do not force the old release to start.
    The new version may have changed the data format.

UMA blocks updates and removal. Back up `/opt/myapp/`, `/opt/uma/apps/myapp/`
and any data `myapp` stores elsewhere. Follow the recovery instructions for `myapp`.
