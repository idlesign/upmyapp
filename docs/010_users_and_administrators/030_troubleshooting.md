# Troubleshoot an update

Run `uma diag myapp`. In `operations[0]`, check the latest operation's `status`,
`stage`, [`error`](../020_developers/030_api.md#failure-codes) and `msg`, then compare `target`
with the installed `version`.

## Why can't I update `myapp` from its web interface?

Check whether `myapp` supports in-app updates. If it does,
look for these fields in `uma diag myapp`:

| Diagnostic field | What to do |
|---|---|
| `recovery_required: true` | Follow the [manual recovery procedure](#manual-recovery). |
| `status: running` in the latest operation | Wait for it to finish. |
| `policy_error: true` | Check the YAML, owner and permissions of `local.yml`. |
| `source_change_pending: true` | Review the new index and confirm it with `uma up myapp`. |
| `source_url: null` | Supply a newer package or [configure an index](020_administration.md#choose-an-update-source). |
| `capabilities.update: false` | Check the conditions above and whether the administrator set `update: false`. |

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
    If `recovery_required` is true, do not force the old release to start.
    The new version may have changed the data format.

UMA blocks updates and removal. Back up `/opt/myapp/`, `/opt/uma/apps/myapp/`
and any data `myapp` stores elsewhere. Follow the recovery instructions for `myapp`.
