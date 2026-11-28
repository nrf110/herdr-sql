# Changelog

## 0.1.1

- Use a supported macOS ARM64 runner.
- Link Linux helpers against libpq 17+ to avoid duplicate parser symbols; check the runtime library before installation.

## 0.1.0

- Native Herdr workbench with PostgreSQL and SQLite data sources, catalog browser, query consoles, completion and saved drafts.
- Self-contained Rust helper with persistent sessions, cancellation, bounded query results and desktop credential storage.
- Authenticated local transport resilient to native idle read timeouts.
- Platform-specific release archives, checksummed installation and upgrades that preserve local data.
