# ADR 0019: Version the schema with embedded migrations

- Status: accepted
- Date: 2026-12-25

## Context

The bot stores data in one local SQLite file that survives container replacements, so a binary can meet a database created by an older version. Startup previously applied one idempotent schema file and only created missing objects. Adding a column or correcting an index required `ALTER`/`DROP` statements that had no record of whether they had already run, and an old binary could not tell that a newer binary had changed the schema. The schema was also authored under `dev/`, a path the Docker build had to copy only for `include_str!`.

## Decision

Keep the schema with the database client under `src/infra/database/`: `schema.sql` is the frozen version 0 baseline, and `migrations/` holds numbered SQL migrations in version order. Both are embedded into the binary with `include_str!`, so the runtime image needs no schema files and the build needs no extra copy.

The baseline is exactly the deployed v0 shape. The `is_processed` column and the corrected `attachments_pending` index were never deployed at v0, so migration 1 adds the column and replaces the old `(id)` partial index with `(kind, id) WHERE transcribed = 0`. A fresh database starts at version 0 and follows the same migration path as an existing one, avoiding a separate latest-schema snapshot that could drift.

A short runner over the SQLx pool tracks the version in `PRAGMA user_version`. It acquires one connection, takes `BEGIN IMMEDIATE` before reading the version so two processes cannot both read the same old version, applies the idempotent baseline only at version 0, then runs each migration above the current version. Each migration sets `user_version` to its target in the same transaction, and the runner commits once. On any failure it rolls back and returns an error naming the version; the file is left at its prior schema and version. A database whose version exceeds the latest known migration is refused with a typed error rather than guessed at.

SQLite DDL, DML, and `PRAGMA user_version` are transactional. The runner formats the trusted integer from the migration array into the pragma because SQLite does not bind pragma values as parameters. Migration numbers are the versions, and a test checks that the filenames and array positions are contiguous.

Shipped migrations are immutable: once a version has shipped, a schema change appends the next numbered migration rather than editing an earlier one. The baseline stays idempotent only for v0 compatibility; numbered migrations run once per database and may use ordinary `ALTER`, `DROP`, and `CREATE` statements.

## Consequences

- a fresh database and an existing v0 database converge on the same schema at startup without operator action
- a failed upgrade changes neither schema nor version, because the whole attempt is one transaction
- an older binary refuses a newer database instead of operating against an unknown shape
- no migration metadata table or new dependency is added; `PRAGMA user_version` is the single source of version truth
- export still opens an existing database without migrating it, while `start` runs migrations before services receive the pool
- the Docker build no longer copies `dev/`; the baseline and migrations travel with `src/`
- shipped migration files must not be edited, so corrections are always a new numbered migration

## Alternatives considered

- `sqlx::migrate!`: reuses SQLx tooling, but introduces its own metadata table, still does not satisfy the `PRAGMA user_version` criterion, and adds a migration mechanism the embedded build did not need.
- Continue applying idempotent statements on every startup: works for additive objects, but cannot reliably alter or drop existing schema and has no way to detect a newer file.
- A manual migration command run by the operator: explicit, but leaves startup unable to raise an existing volume and makes deployment depend on an extra step.

## Related

- [ADR 0005: keep received messages in a local database](0005-local-sqlite-storage.md)
