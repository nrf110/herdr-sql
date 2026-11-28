# Herdr SQL workbench

A native Herdr mod for PostgreSQL and SQLite. Each workbench tab has its own database explorer, query consoles and live connections. Connections originate on the desktop, even when the active Herdr space is remote.

## Install

Download the latest stable release from [GitHub Releases](https://github.com/nrf110/herdr-sql/releases). Prebuilt helpers target macOS and Linux on ARM64 and x86-64. Windows is not supported. Linux requires libpq 17 or newer (`libpq5` from the [PostgreSQL package repository](https://www.postgresql.org/download/linux/ubuntu/)) and a running desktop Secret Service for saved passwords.

```sh
curl -fsSLO https://github.com/nrf110/herdr-sql/releases/latest/download/install.sh
bash install.sh
```

Pass a version (for example `bash install.sh v0.1.1`) to install a specific release. The installer checks the archive's SHA-256 checksum before extracting it. No Rust or Python is needed to install a release.

Open **Open SQL workbench** in Herdr's command palette, or run:

```sh
herdr-app do tab.new '{"mod":"sql","name":"SQL"}'
```

### Updates

Release installations check GitHub for a newer stable version when opening the workbench, at most once per 24 hours. **Check for updates** bypasses that cache. If a newer release is available, the workbench shows the installed and available versions and offers **Install update**.

Updates require confirmation. Close other SQL workbench panes and all console/object tabs first, saving drafts and finishing transactions. The installer downloads and verifies the archive before checking that the workbench is still clear and applying the update. No SQL is replayed and no update is installed silently. Source builds are excluded from automatic updates.

### Build from source

Requires a Herdr app installation, Rust 1.93.1, Cargo, and native C build tools (Xcode Command Line Tools on macOS, a C compiler, make, Perl, libclang, libpq 17+ and D-Bus development headers on Linux).

```sh
bash scripts/install.sh
herdr-app check "${HERDR_APP_HOME:-$HOME/.config/herdr-app}/mods/sql"
herdr-app do tab.new '{"mod":"sql","name":"SQL"}'
```

The installer builds a Rust executable with bundled SQLite and the PostgreSQL parser. macOS also bundles libpq and OpenSSL; Linux links the system libpq to avoid collisions between the parser and statically linked libpq. The installer refuses to overwrite an unrelated mod. Save drafts, finish transactions and close workbench tabs before reinstalling. The executable is installed at `data/sql/bin/herdr-sql-helper`, outside the watched mod directory. Existing profile and draft catalogs and Keychain entries are reused; macOS may ask permission for the new executable to access a saved password.

## Use

Add a data source, then open a console for that source. SQLite requires an existing database file on the desktop. PostgreSQL defaults to certificate and hostname verification; choose `disable` only for intentional local development. Entered passwords are saved in the desktop credential store (macOS Keychain on macOS), not the profile catalog. A new source with a blank password uses libpq password-file authentication. Editing a source without entering another password preserves the saved password if the connection identity is unchanged. Use Password to replace or clear it. Test connection never saves a password.

Test connection uses a separate process with a 15-second deadline, including credential lookup and database connection. If the helper itself is unresponsive, the form releases the Test button after 20 seconds.
PostgreSQL consoles use the same hostname resolution and address fallback as Test connection, including IPv4-only servers addressed as `localhost`.

Run executes the selection exactly, or the statement at the caret when nothing is selected. Run script executes all statements. Consoles keep independent sessions; an explicit transaction persists across runs. Errors stop a script without silently rolling back or retrying it. A transport failure requires explicit reconnect and never replays a query.

Herdr's socket API imposes a 30-second native read timeout, even when the helper is healthy. The client continues reading on that specific timeout without reconnecting or replaying SQL. EOF and other transport failures still disconnect the session. Protocol frames are limited to 4 MiB and writes are split to stay within the host's 1 MiB per-call limit.

One helper process belongs to each workbench. It closes database connections and exits when the owner socket closes. Each console has its own serial database worker; catalog and test operations never share that console's transaction. `data/sql/helper.log` records only bounded lifecycle events, never SQL, protocol frames, credentials or returned data.

ANSI mode changes completion vocabulary, not the connected engine or SQL semantics. Complete uses catalog metadata; Refresh reloads the source's catalog. Preview opens a separate read-only connection and returns at most 100 rows.

Each result retains up to 500 rows and 1 MiB of display data, subject to an 8 MiB run-wide limit. The engine still executes the entire statement. Drafts are saved only on request and may contain sensitive SQL literals. Removing a source does not remove the database.

## Tests

Run the SQLite contract and Rust unit tests:

```sh
cargo test --locked --manifest-path helper/Cargo.toml
```

Run both engines with a disposable PostgreSQL container:

```sh
bash tests/run-postgres.sh
```

Run the JavaScript transport and update regression tests with Bun:

```sh
bun test tests/transport.test.js
bun test tests/updates.test.js
```

## Releases

The helper's `Cargo.toml` version is the release version. Update it and `Cargo.lock`, document the change, commit, and push a matching `vMAJOR.MINOR.PATCH` tag. GitHub Actions builds and checks each platform, runs the PostgreSQL integration suite, then publishes archives and checksums only after all jobs pass.

macOS binaries are not Developer ID signed or notarized at present. Keychain may request permission after an upgrade. Release archives include third-party dependency license notices.

Licensed under MIT. See [LICENSE](LICENSE).
