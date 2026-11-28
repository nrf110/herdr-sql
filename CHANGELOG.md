# Changelog

## 0.1.3

- Check for updates on workbench open, at most once daily, with a manual check action.
- Show current and available release versions and install verified updates with explicit confirmation.
- Require other workbenches and console tabs to be closed before applying an update.

## 0.1.2

- Bound the source-loading request to 20 seconds and allow retry after a failed helper startup.

## 0.1.1

- Use a supported macOS ARM64 runner.
- Link Linux helpers against libpq 17+ to avoid duplicate parser symbols; check the runtime library before installation.

## 0.1.0

- Native Herdr workbench with PostgreSQL and SQLite data sources, catalog browser, query consoles, completion and saved drafts.
- Self-contained Rust helper with persistent sessions, cancellation, bounded query results and desktop credential storage.
- Authenticated local transport resilient to native idle read timeouts.
- Platform-specific release archives, checksummed installation and upgrades that preserve local data.
