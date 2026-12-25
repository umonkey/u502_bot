# u502_bot

Rust Telegram bot for a local car community. `u502 start` long-polls Telegram (`teloxide`), stores every message in SQLite, and runs services beside it: ingest, transcribe audio/video through OpenRouter, deliver queued replies, prune old rows. `u502 export` writes one local day of a chat to Markdown.

User-facing behavior lives in `docs/features/<feature>/README.md` and `docs/Install.md`; decisions live in `docs/adr/NNNN-slug.md`. Read the relevant ADR before changing a design they cover, and run `make format-docs` after editing `docs/`.

## Workflow

- Always load the `wave-orchestrator` skill before planning and executing any change.

## Commands

Run from the repository root; these are the canonical verification commands.

```bash
make format       # cargo fmt --all
make test         # cargo test
make lint         # cargo clippy --all-targets --all-features -- -D warnings
make check        # lint + test (default target)
make format-docs  # prettier on Markdown (needs npx)
```

CI runs `make check` and `cargo fmt --all -- --check`. Running the bot needs `TELEGRAM_API_TOKEN`, `OPENROUTER_API_KEY`, and `DATABASE_PATH`; see `docs/Install.md`. There is no Docker daemon in the development container; images are built by CI.

## Layout

- `src/main.rs` calls `cli::run()`.
- `src/cli/`: one module per subcommand, routed from the `Command` enum in `src/cli/mod.rs`. New subcommands are added there. `start.rs` composes clients, repositories, and services; `export.rs` initializes neither tracing nor Sentry.
- `src/shared/`: crate-wide types (`Error`, `Result`, config names, metric names, `Day`, text truncation).
- `src/infra/`: one client per external system (config, database, ffmpeg, openrouter, sentry, signal, telegram_bot).
- `src/domains/`: models and repositories (`message`, `attachment`, `outbox`); each owns its SQL.
- `src/services/`: long-running loops (ingestor, transcriber, outbox, pruner) plus shutdown and wake primitives.
- `src/infra/database/schema.sql` and `src/infra/database/migrations/`: embedded baseline and numbered migrations, applied in a transaction at startup and tracked with `PRAGMA user_version`.

## Layering

- `shared` is cross-cutting: never a client, SQL, or a loop, and it names nothing above it.
- `infra` clients wrap exactly one external system; they never call each other, hold SQL, or contain domain logic. The Sentry sink is the exception.
- `domains` repositories own the SQL for their data.
- `services` loop over time and own no SQL and no clients of their own; they use what they were given.
- `cli` composes everything; the Telegram client must not know a database exists.

## Conventions

- Edition 2024, stable toolchain; clippy passes with `-D warnings`; run `make format` before committing.
- No `unwrap()` in runtime paths; return or handle errors via the crate `Error`/`Result`.
- Configuration is read only in `src/infra/config.rs`, and every variable resolves `<NAME>_FILE` first, then `<NAME>`. Never log or commit the token, the OpenRouter key, or the DSN; `.secrets/` and `.env` stay git-ignored.
- Schema, shutdown, and metric changes must keep the matching feature docs and ADRs accurate.

## Comments

- Only comment what is crucial to understanding an algorithm; otherwise avoid comments.

## Out of scope

- Project-level skills live in `.agents/skills`.
