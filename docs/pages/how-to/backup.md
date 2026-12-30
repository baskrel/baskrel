# Back up and restore a local shop

Use this procedure for a generated Storefront project on Unix, with a private PostgreSQL cluster under `local/pgdata`. Restore on a compatible machine with the **same PostgreSQL major version**. For a separately hosted production database, use the backup and recovery procedure for that service.

For Compose shops the database lives in the `orders` volume. Back up that volume separately while the shop is stopped. The project archive below excludes it.

A Git clone alone omits the ignored `local/` directory. An archive of a memory-mode project keeps the files but cannot save orders held in the running process.

## Ask your assistant

With the read-only [stock connector](https://github.com/baskrel/baskrel-storefront/blob/main/mcp/README.md), note a count before you stop the shop and compare it after a restore. The connector cannot make or restore a backup.

```text
How many woo-beanie are on hand right now? I want to compare the number after a restore.
```

## Stop writes

1. Record the project path, selected catalogue and [stock for a known SKU](storage.md). Keep the last confirmed order number for comparison.
2. Stop the preview with Ctrl+C. Wait for it to exit. Pause other tools that modify this project.
3. In the project root, read `cat local/pgdata/PG_VERSION`. Run the matching `pg_ctl status -D local/pgdata`. Continue only if it reports that no server is running. A missing command or a permissions error leaves the status unknown.

If the preview reported a shutdown error, resolve it before copying. Never delete a PostgreSQL lock file to force a backup.

## Archive the stopped project

Set `backup_root` to a private directory outside the project on protected storage. The archive can include customer data, local settings and secrets. Keep it out of Git, issue attachments and public sites.

```sh
backup_root="$HOME/baskrel-backups"
umask 077
mkdir -p "$backup_root" &&
  archive_dir="$(mktemp -d "$backup_root/shop.XXXXXXXX")" &&
  archive="$archive_dir/shop.tar.gz" &&
  tar --exclude=./target --exclude=./.git -czf "$archive" . &&
  tar -tzf "$archive" >/dev/null &&
  printf 'Backup: %s\n' "$archive"
```

Check for errors and keep the printed path. The archive includes the source, lockfile, configuration, CSV and stopped cluster. Keep version history separately. Copy the archive to protected storage on another device before relying on it.

## Test the restore in a fresh directory

In the same shell, leave the original store stopped. For a later restore, set `archive` to the full path of your trusted backup first.

```sh
restore="$(mktemp -d "$HOME/shop-restore.XXXXXXXX")" &&
  tar -xzf "$archive" -C "$restore" &&
  cd "$restore" &&
  cat local/pgdata/PG_VERSION &&
  baskrel doctor --json
```

Check that the catalogue and PostgreSQL mode match. Run `baskrel dev` in the restored directory. Compare the known SKU with the recorded counts. For a disposable rehearsal, place a sample order and check that numbering continues. Stop the restored preview before restarting the original.

If counts differ, compare the [exact catalogue and history](storage.md). Keep both copies intact. A backup predates later orders, so reconcile subsequent writes before replacing an active store.
