# Fix a local startup problem

For [Podman or Docker](storefront/start.md), check the first error in the terminal where you started the preview. For Compose use `podman compose logs storefront` or `docker compose logs storefront` from the project directory. Podman needs a Compose provider. The image includes the PostgreSQL tools used by Compose.

For a native project, enter the directory with `Cargo.toml` and `baskrel.toml` and run `baskrel doctor --json`. Start with the first failure. After fixing it, repeat the check and run `baskrel dev`.

## Look up the message

| Message contains | Go to |
| --- | --- |
| `127.0.0.1:4317 is busy` | [Port 4317 is busy](#port-4317-is-busy) |
| `This project has saved orders` | [Saved orders require PostgreSQL](#saved-orders-require-postgresql) |
| `Run this command from a Baskrel project with a regular` | [Command or project missing](#command-or-project-missing) |
| `already exists. Choose a new directory name` | [Command or project missing](#command-or-project-missing) |
| `Cannot read baskrel.toml` or `Invalid baskrel.toml` | Fix the file. It accepts `name`, `catalogue` and `headless`. See [settings](../reference/storefront/project.md#shop-settings). |
| `Set a store name in baskrel.toml` | Give `name` a value. |
| `Set catalogue in baskrel.toml to demo, empty, or local/products.csv` | Use one of those three values. |
| `Found local/products.csv` | Restore `baskrel.toml` and select the file. |
| `Empty local/products.csv` | [Check the import](storefront/import-errors.md) or choose an empty catalogue. |

If none matches, [collect the facts and report it](help.md).

## Command or project missing

If you chose the native CLI and the shell cannot find `baskrel`, check that Cargo’s binary directory is on your path. Follow the [CLI installation steps](../tutorials/pickup.md) if needed. In a Storefront checkout you can also use the project directly.

```sh
cargo +stable run --locked -- verify
cargo +stable run --locked -- dev
```

If the CLI refuses an existing directory, enter that project or choose a fresh name for a new one. Keep existing files in place.

## Port 4317 is busy

Stop the launch attempt. Check your other terminals for a previous preview. Stop it with Ctrl+C only after confirming ownership and [checking its storage mode](storage.md). Leave an unknown service alone. Wait for your own startup message before querying stock.

## Saved orders require PostgreSQL

For a native project, restore the original configuration. On Unix, put the matching PostgreSQL server tools together in one absolute directory on `PATH`. Check the required major version in `local/pgdata/PG_VERSION` and compare it with `postgres --version`.

```sh
command -v psql initdb pg_ctl postgres
```

Preserve the database directory. If startup still fails, inspect `local/pgdata/development.log` locally. Keep logs private and [work from a backup](backup.md) before attempting recovery.

## The browser shows JSON or an empty shop

An empty shop is expected after `baskrel new NAME`. For a sample project use `baskrel new demo-shop --demo`. In an existing native or Compose shop check `headless` and `catalogue` in `baskrel.toml`. A headless store exposes the [read-only endpoints](../reference/storefront.md) and an empty catalogue has no items. Set `headless = false` for HTML or [select a catalogue](import.md), then restart. A checkout probe reporting `no_stock` means no item was available online for that check.
