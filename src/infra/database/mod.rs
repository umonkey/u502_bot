//! Asynchronous, domain-agnostic SQLite client.
//!
//! [`Database`] owns the pooled connection lifecycle and runs the startup migrations. It knows no
//! tables and offers no statement helpers: callers own their SQL and run it against [`Database::pool`],
//! so repositories live in `src/domains/` and domain semantics stay outside this module. The baseline
//! schema and numbered migrations are embedded at build time from `src/infra/database/`; nothing is
//! read from disk at runtime. Under WAL a reader sees the last committed snapshot while another
//! connection writes, which the file-backed pool sizes for; in exchange, a transaction must take the
//! write lock with its first statement.

use std::path::Path;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use sqlx::{Sqlite, SqliteConnection, pool::PoolOptions};

use crate::shared::result::{Error, Operation, Result};

/// Version 0 baseline schema, baked into the binary at build time.
const BASELINE: &str = include_str!("schema.sql");

struct Migration {
    #[cfg_attr(not(test), allow(dead_code))]
    file: &'static str,
    sql: &'static str,
}

/// Numbered migrations in version order; the file prefix is the target version.
const MIGRATIONS: &[Migration] = &[Migration {
    file: "0001_processed_flag_and_pending_index.sql",
    sql: include_str!("migrations/0001_processed_flag_and_pending_index.sql"),
}];

/// Latest schema version this binary can apply.
#[cfg(test)]
pub(crate) const CURRENT_VERSION: u32 = MIGRATIONS.len() as u32;

/// A pooled SQLite connection shared with the repositories that own their SQL.
pub struct Database {
    pool: SqlitePool,
}

impl Database {
    /// Opens the database file at `path`, creating it and its parent directory when missing.
    ///
    /// The connection enables WAL journaling, a five-second busy timeout, and foreign keys, and the pool
    /// holds up to [`MAX_CONNECTIONS`] of them, so a reader proceeds while another connection writes.
    /// SQLite admits one writer, and a deferred `BEGIN` takes the write lock on the first write, so a
    /// transaction must write first: a read followed by a write can instead fail with
    /// `SQLITE_BUSY_SNAPSHOT`, which the busy timeout does not retry.
    ///
    /// WAL is applied on the first connection, before any service exists, so no two connections race to
    /// switch a new file out of rollback mode.
    pub async fn connect(path: &Path) -> Result<Self> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            tokio::fs::create_dir_all(parent).await.map_err(|source| {
                Error::CreateDatabaseDirectory {
                    path: parent.to_path_buf(),
                    source,
                }
            })?;
        }

        let options = base_options()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);

        Self::open(pool_options(MAX_CONNECTIONS), options).await
    }

    #[cfg(test)]
    pub(crate) async fn connect_in_memory() -> Result<Self> {
        // Each connection to `:memory:` is its own database, so a test keeps a single one.
        Self::open(pool_options(1), base_options().in_memory(true)).await
    }

    /// Raises the database to the latest schema version inside one write transaction.
    pub async fn migrate(&self) -> Result<()> {
        self.apply_migrations(BASELINE, MIGRATIONS).await
    }

    async fn apply_migrations(&self, baseline: &str, migrations: &[Migration]) -> Result<()> {
        let mut connection = self.pool.acquire().await?;
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *connection)
            .await?;

        let final_version =
            match migrate_in_transaction(&mut connection, baseline, migrations).await {
                Ok(version) => version,
                Err(error) => {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *connection).await;

                    return Err(error);
                }
            };

        if let Err(source) = sqlx::query("COMMIT").execute(&mut *connection).await {
            let _ = sqlx::query("ROLLBACK").execute(&mut *connection).await;

            return Err(Error::DatabaseMigrationFailed {
                version: final_version,
                source: Box::new(source),
            });
        }

        Ok(())
    }

    /// Hands the pool to a repository.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Closes every pooled connection, checkpointing the write-ahead log.
    ///
    /// Callers invoke it after the services stopped, so no repository is still holding a connection.
    pub async fn close(self) {
        self.pool.close().await;
    }

    async fn open(pool: PoolOptions<Sqlite>, options: SqliteConnectOptions) -> Result<Self> {
        let pool = pool.connect_with(options).await?;

        Ok(Self { pool })
    }
}

impl From<sqlx::Error> for Error {
    fn from(source: sqlx::Error) -> Self {
        Self::External {
            operation: Operation::Database,
            source: Box::new(source),
        }
    }
}

async fn migrate_in_transaction(
    connection: &mut SqliteConnection,
    baseline: &str,
    migrations: &[Migration],
) -> Result<u32> {
    let current: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut *connection)
        .await?;
    let supported = migrations.len() as u32;

    if current < 0 || current > i64::from(supported) {
        return Err(Error::DatabaseNewerVersion {
            found: current,
            supported,
        });
    }

    let current = current as u32;
    if current == 0 {
        execute_migration(connection, baseline, 0).await?;
    }

    let mut version = current;
    for (index, migration) in migrations.iter().enumerate() {
        let target = index as u32 + 1;
        if target <= current {
            continue;
        }

        execute_migration(connection, migration.sql, target).await?;
        set_user_version(connection, target).await?;
        version = target;
    }

    Ok(version)
}

async fn execute_migration(
    connection: &mut SqliteConnection,
    sql: &str,
    version: u32,
) -> Result<()> {
    sqlx::raw_sql(sql)
        .execute(&mut *connection)
        .await
        .map_err(|source| Error::DatabaseMigrationFailed {
            version,
            source: Box::new(source),
        })?;

    Ok(())
}

async fn set_user_version(connection: &mut SqliteConnection, version: u32) -> Result<()> {
    sqlx::query(&format!("PRAGMA user_version = {version}"))
        .execute(&mut *connection)
        .await
        .map_err(|source| Error::DatabaseMigrationFailed {
            version,
            source: Box::new(source),
        })?;

    Ok(())
}

/// Connection settings shared by file-backed and in-memory databases.
fn base_options() -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .busy_timeout(Duration::from_secs(5))
        .foreign_keys(true)
}

/// File-backed connections the pool may open.
///
/// WAL lets a reader see the last committed snapshot while another connection writes, so the pool no
/// longer has to make every read wait for the ingestor's commit. SQLite still admits one writer, so the
/// cap buys read concurrency, not write concurrency.
const MAX_CONNECTIONS: u32 = 4;

fn pool_options(max_connections: u32) -> PoolOptions<Sqlite> {
    SqlitePoolOptions::new().max_connections(max_connections)
}

#[cfg(test)]
mod tests {
    use sqlx::Row;

    use super::*;

    async fn user_version(database: &Database) -> i64 {
        sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(database.pool())
            .await
            .expect("user version lookup should succeed")
    }

    async fn schema_snapshot(database: &Database) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT type || ':' || name || ':' || COALESCE(sql, '') AS entry \
             FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
        )
        .fetch_all(database.pool())
        .await
        .expect("schema lookup should succeed")
    }

    async fn pending_index_sql(database: &Database) -> String {
        sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'attachments_pending'",
        )
        .fetch_one(database.pool())
        .await
        .expect("pending index should exist")
    }

    async fn seed_v0(database: &Database) {
        sqlx::raw_sql(BASELINE)
            .execute(database.pool())
            .await
            .expect("v0 baseline should apply");
        sqlx::query(
            "INSERT INTO messages (chat_id, message_id, received_at, sender_name, message) \
             VALUES (1, 2, 3, 'Ada', 'hello')",
        )
        .execute(database.pool())
        .await
        .expect("message should store");
        sqlx::query(
            "INSERT INTO attachments \
             (chat_id, message_id, kind, file_id, mime_type, duration_seconds, file_size) \
             VALUES (1, 2, 'audio', 'file-1', 'audio/ogg', 3, 2048)",
        )
        .execute(database.pool())
        .await
        .expect("attachment should store");
        sqlx::query(
            "INSERT INTO outbox (chat_id, thread_id, added_at, message) VALUES (1, 2, 4, 'reply')",
        )
        .execute(database.pool())
        .await
        .expect("outbox row should store");
    }

    #[test]
    fn baseline_is_the_deployed_v0_shape() {
        assert!(!BASELINE.contains("is_processed"));
        assert!(BASELINE.contains("CREATE TABLE IF NOT EXISTS messages"));
        assert!(BASELINE.contains("CREATE TABLE IF NOT EXISTS attachments"));
        assert!(BASELINE.contains("CREATE INDEX IF NOT EXISTS outbox_sent"));
        assert!(BASELINE.contains(
            "CREATE INDEX IF NOT EXISTS attachments_pending ON attachments (id) WHERE transcribed = 0"
        ));
    }

    #[test]
    fn migrations_are_contiguous_and_match_their_files() {
        assert_eq!(CURRENT_VERSION, MIGRATIONS.len() as u32);

        for (index, migration) in MIGRATIONS.iter().enumerate() {
            let expected = index as u32 + 1;
            let digits = migration
                .file
                .split('_')
                .next()
                .expect("migration filename should have a number");
            let number: u32 = digits
                .parse()
                .expect("migration filename should start with a number");
            assert_eq!(number, expected);
            assert!(migration.file.ends_with(".sql"));

            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/infra/database/migrations")
                .join(migration.file);
            let contents = std::fs::read_to_string(&path).expect("migration file should exist");
            assert_eq!(contents, migration.sql);
        }
    }

    #[tokio::test]
    async fn fresh_database_reaches_the_latest_version() {
        let database = Database::connect_in_memory()
            .await
            .expect("in-memory database should open");

        database.migrate().await.expect("database should migrate");

        assert_eq!(user_version(&database).await, i64::from(CURRENT_VERSION));
        let columns: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_table_info('messages') WHERE name = 'is_processed'",
        )
        .fetch_one(database.pool())
        .await
        .expect("column lookup should succeed");
        assert_eq!(columns, 1);

        let index = pending_index_sql(&database).await;
        assert!(index.contains("(kind, id)"));
        assert!(index.contains("WHERE transcribed = 0"));
    }

    #[tokio::test]
    async fn populated_v0_database_upgrades_and_preserves_rows() {
        let database = Database::connect_in_memory()
            .await
            .expect("in-memory database should open");
        seed_v0(&database).await;
        assert_eq!(user_version(&database).await, 0);

        database
            .migrate()
            .await
            .expect("v0 database should upgrade");

        assert_eq!(user_version(&database).await, i64::from(CURRENT_VERSION));
        let row = sqlx::query(
            "SELECT message, is_processed FROM messages WHERE chat_id = 1 AND message_id = 2",
        )
        .fetch_one(database.pool())
        .await
        .expect("message should survive");
        assert_eq!(
            row.get::<Option<String>, _>("message").as_deref(),
            Some("hello")
        );
        assert_eq!(row.get::<i64, _>("is_processed"), 0);

        let attachment: (String, i64) = sqlx::query_as(
            "SELECT kind, transcribed FROM attachments WHERE chat_id = 1 AND message_id = 2",
        )
        .fetch_one(database.pool())
        .await
        .expect("attachment should survive");
        assert_eq!(attachment, ("audio".to_owned(), 0));

        let outbox: (Option<i64>, String) =
            sqlx::query_as("SELECT thread_id, message FROM outbox WHERE chat_id = 1")
                .fetch_one(database.pool())
                .await
                .expect("outbox row should survive");
        assert_eq!(outbox, (Some(2), "reply".to_owned()));

        let index = pending_index_sql(&database).await;
        assert!(index.contains("(kind, id)"));
    }

    #[tokio::test]
    async fn migrating_again_changes_nothing_and_does_not_rerun_migrations() {
        let database = Database::connect_in_memory()
            .await
            .expect("in-memory database should open");
        database.migrate().await.expect("database should migrate");
        let version = user_version(&database).await;
        let schema = schema_snapshot(&database).await;

        database
            .migrate()
            .await
            .expect("second migration should be a no-op");

        assert_eq!(user_version(&database).await, version);
        assert_eq!(schema_snapshot(&database).await, schema);
    }

    #[tokio::test]
    async fn failed_upgrade_rolls_back_schema_and_version() {
        let database = Database::connect_in_memory()
            .await
            .expect("in-memory database should open");
        seed_v0(&database).await;
        let failing = [Migration {
            file: "0001_failing.sql",
            sql: "DROP INDEX attachments_pending; \
                  ALTER TABLE messages ADD COLUMN is_processed INTEGER NOT NULL DEFAULT 0; \
                  INSERT INTO messages (chat_id, message_id, received_at) VALUES (1, 2, 3);",
        }];

        let error = database
            .apply_migrations(BASELINE, &failing)
            .await
            .expect_err("failing migration should be reported");

        assert!(matches!(
            &error,
            Error::DatabaseMigrationFailed { version, .. } if *version == 1
        ));
        assert!(error.to_string().contains("rolled back"));
        assert!(std::error::Error::source(&error).is_some());
        assert_eq!(user_version(&database).await, 0);
        let columns: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_table_info('messages') WHERE name = 'is_processed'",
        )
        .fetch_one(database.pool())
        .await
        .expect("column lookup should succeed");
        assert_eq!(columns, 0);
        let indexes: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'attachments_pending'",
        )
        .fetch_one(database.pool())
        .await
        .expect("index lookup should succeed");
        assert_eq!(indexes, 1);
        let messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(database.pool())
            .await
            .expect("message count should succeed");
        assert_eq!(messages, 1);
    }

    #[tokio::test]
    async fn newer_database_version_is_refused() {
        let database = Database::connect_in_memory()
            .await
            .expect("in-memory database should open");
        sqlx::raw_sql(BASELINE)
            .execute(database.pool())
            .await
            .expect("v0 baseline should apply");
        let newer = CURRENT_VERSION + 1;
        sqlx::raw_sql(&format!("PRAGMA user_version = {newer}"))
            .execute(database.pool())
            .await
            .expect("newer version should be recorded");
        let schema = schema_snapshot(&database).await;

        let error = database
            .migrate()
            .await
            .expect_err("newer database should be refused");

        assert!(matches!(
            error,
            Error::DatabaseNewerVersion { found, supported }
                if found == i64::from(newer) && supported == CURRENT_VERSION
        ));
        assert_eq!(user_version(&database).await, i64::from(newer));
        assert_eq!(schema_snapshot(&database).await, schema);
    }

    #[tokio::test]
    async fn connect_creates_the_database_file_and_parent_directory() {
        let directory =
            std::env::temp_dir().join(format!("u502-database-test-{}", std::process::id()));
        let path = directory.join("nested").join("database.sqlite");

        let database = Database::connect(&path)
            .await
            .expect("database should open");
        database.migrate().await.expect("database should migrate");

        let id: i64 = sqlx::query_scalar(
            "INSERT INTO messages (chat_id, message_id, received_at) VALUES (?, ?, ?) RETURNING id",
        )
        .bind(1_i64)
        .bind(2_i64)
        .bind(3_i64)
        .fetch_one(database.pool())
        .await
        .expect("insert should succeed");
        assert_eq!(id, 1);
        assert!(path.exists());

        drop(database);
        std::fs::remove_dir_all(&directory).expect("test directory should be removable");
    }

    async fn connect_temporary() -> (tempfile::TempDir, Database) {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let database = Database::connect(&directory.path().join("database.sqlite"))
            .await
            .expect("database should open");
        database.migrate().await.expect("database should migrate");

        (directory, database)
    }

    #[tokio::test]
    async fn file_database_uses_wal() {
        let (_directory, database) = connect_temporary().await;

        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(database.pool())
            .await
            .expect("journal mode lookup should succeed");
        assert_eq!(journal_mode, "wal");

        database.close().await;
    }

    #[tokio::test]
    async fn a_read_completes_while_a_write_transaction_is_open() {
        let (_directory, database) = connect_temporary().await;

        let mut transaction = database
            .pool()
            .begin()
            .await
            .expect("transaction should begin");
        sqlx::query("INSERT INTO messages (chat_id, message_id, received_at) VALUES (?, ?, ?)")
            .bind(1_i64)
            .bind(2_i64)
            .bind(3_i64)
            .execute(&mut *transaction)
            .await
            .expect("insert should succeed");

        let count: i64 = tokio::time::timeout(
            Duration::from_secs(2),
            sqlx::query_scalar("SELECT COUNT(*) FROM messages").fetch_one(database.pool()),
        )
        .await
        .expect("read should not wait for the open write transaction")
        .expect("read should succeed");

        assert_eq!(count, 0);

        transaction
            .rollback()
            .await
            .expect("rollback should succeed");
        database.close().await;
    }

    #[tokio::test]
    async fn concurrent_writers_and_readers_do_not_fail() {
        let (_directory, database) = connect_temporary().await;

        let mut tasks = Vec::new();
        for writer in 0..4_i64 {
            let pool = database.pool().clone();
            tasks.push(tokio::spawn(async move {
                for row in 0..10_i64 {
                    sqlx::query(
                        "INSERT INTO messages (chat_id, message_id, received_at) VALUES (?, ?, ?)",
                    )
                    .bind(writer)
                    .bind(row)
                    .bind(row)
                    .execute(&pool)
                    .await?;
                }

                Ok::<(), sqlx::Error>(())
            }));
        }
        for _ in 0..2 {
            let pool = database.pool().clone();
            tasks.push(tokio::spawn(async move {
                for _ in 0..10 {
                    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM messages")
                        .fetch_one(&pool)
                        .await?;
                }

                Ok::<(), sqlx::Error>(())
            }));
        }

        for task in tasks {
            task.await
                .expect("task should not panic")
                .expect("statement should not fail");
        }

        database.close().await;
    }
}
