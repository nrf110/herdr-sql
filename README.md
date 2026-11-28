# Herdr SQL workbench

A native Herdr mod for PostgreSQL and SQLite. Each workbench tab has its own database explorer, query consoles and live connections. Connections originate on the desktop, even when the active Herdr space is remote.

## Install

Requires Python 3.11 or newer and a Herdr app installation. From this directory:

```sh
python3 scripts/install.py
herdr-app check "${HERDR_APP_HOME:-$HOME/.config/herdr-app}/mods/sql"
herdr-app do tab.new '{"mod":"sql","name":"SQL"}'
```

The installer uses binary wheels for the pinned PostgreSQL driver and parser. It refuses to overwrite an unrelated mod. Re-run it after source changes. The private virtual environment and profile catalog live under `data/sql` in the Herdr app home, outside the mod directory.

## Use

Add a data source, then open a console for that source. SQLite requires an existing database file on the desktop. PostgreSQL defaults to certificate and hostname verification; choose `disable` only for intentional local development. Entered passwords are saved in the desktop credential store (macOS Keychain on macOS), not the profile catalog. A new source with a blank password uses libpq password-file authentication. Editing a source without entering another password preserves the saved password if the connection identity is unchanged. Use Password to replace or clear it. Test connection never saves a password.

Test connection uses a separate process with a 15-second deadline, including credential lookup and database connection. If the helper itself is unresponsive, the form releases the Test button after 20 seconds.
PostgreSQL consoles use the same hostname resolution and address fallback as Test connection, including IPv4-only servers addressed as `localhost`.

Run executes the selection exactly, or the statement at the caret when nothing is selected. Run script executes all statements. Consoles keep independent sessions; an explicit transaction persists across runs. Errors stop a script without silently rolling back or retrying it. A transport failure requires explicit reconnect and never replays a query.

Herdr's socket API imposes a 30-second native read timeout, even when the helper is healthy. The client continues reading on that specific timeout without reconnecting or replaying SQL. EOF and other transport failures still disconnect the session. Protocol frames are limited to 4 MiB and writes are split to stay within the host's 1 MiB per-call limit.

ANSI mode changes completion vocabulary, not the connected engine or SQL semantics. Complete uses catalog metadata; Refresh reloads the source's catalog. Preview opens a separate read-only connection and returns at most 100 rows.

Each result retains up to 500 rows and 1 MiB of display data, subject to an 8 MiB run-wide limit. The engine still executes the entire statement. Drafts are saved only on request and may contain sensitive SQL literals. Removing a source does not remove the database.

## Tests

Run the SQLite contract tests using the installed interpreter:

```sh
"${HERDR_APP_HOME:-$HOME/.config/herdr-app}/data/sql/venv/bin/python" -m unittest discover -s tests -v
```

Run both engines with a disposable PostgreSQL container:

```sh
bash tests/run-postgres.sh
```

Run the JavaScript transport regression tests with Bun:

```sh
bun test tests/transport.test.js
```
