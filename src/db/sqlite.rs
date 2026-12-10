//! SQLite driver (local file databases).

use anyhow::{Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqliteQueryResult, SqliteRow};
use sqlx::{AssertSqlSafe, ConnectOptions as _, Connection as _, Row, TypeInfo, ValueRef};

use super::query::{self, Cell};
use super::{ConnectionConfig, decode, pool_options, quote_literal};

/// A SQLite connection has one main database plus any attached ones.
pub(crate) const DATABASES_SQL: &str = "SELECT name FROM pragma_database_list ORDER BY seq";

/// The SQLite library version — the one fact about an embedded engine that
/// needs asking. The database itself is the file the connection opened, and
/// its size comes from the filesystem rather than a query.
pub(crate) const CONNECTION_INFO_SQL: &str = "SELECT sqlite_version()";

pub(crate) const OBJECTS_SQL: &str = "SELECT NULL AS table_schema, name, \
     CASE type WHEN 'view' THEN 'VIEW' ELSE 'BASE TABLE' END AS table_type \
     FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
     ORDER BY name";

/// Every user table, for the ER diagram: SQLite reports foreign keys per
/// table (`pragma_foreign_key_list`), so the diagram loops this list.
pub(crate) const TABLE_NAMES_SQL: &str = "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name";

/// Every column in every user table and view, for the catalog search: owning
/// table, whether it is a view, column name, and declared type.
///
/// `pragma_table_info` is a table-valued function, and SQLite lets its
/// argument be a column from the table to its left, so one row per column of
/// every table comes back in a single statement. There are no schemas, so the
/// first field is a stand-in `NULL`.
pub(crate) const CATALOG_COLUMNS_SQL: &str = "SELECT NULL, m.name, m.type, ti.name, ti.type \
     FROM sqlite_master m JOIN pragma_table_info(m.name) ti \
     WHERE m.type IN ('table', 'view') AND m.name NOT LIKE 'sqlite_%' \
     ORDER BY m.name, ti.cid";

/// Every explicitly created index: owning table, index name, and its columns
/// in index order. `origin = 'c'` skips the auto-indexes behind a `UNIQUE` or
/// `PRIMARY KEY`, whose generated names are noise in a search.
pub(crate) const CATALOG_INDEXES_SQL: &str = "SELECT NULL, m.name, m.type, il.name, \
     (SELECT group_concat(ii.name, ', ') FROM pragma_index_info(il.name) ii) \
     FROM sqlite_master m JOIN pragma_index_list(m.name) il \
     WHERE m.type IN ('table', 'view') AND m.name NOT LIKE 'sqlite_%' \
       AND il.origin = 'c' \
     ORDER BY m.name, il.name";

/// Every trigger: the table or view it is on, its name, and that object's
/// kind. SQLite keeps a trigger's timing and event only inside its `CREATE
/// TRIGGER` text, so the detail line stays empty rather than being guessed at.
pub(crate) const CATALOG_TRIGGERS_SQL: &str = "SELECT NULL, tr.tbl_name, COALESCE(o.type, 'table'), tr.name, '' \
     FROM sqlite_master tr \
     LEFT JOIN sqlite_master o ON o.name = tr.tbl_name AND o.type IN ('table', 'view') \
     WHERE tr.type = 'trigger' \
     ORDER BY tr.tbl_name, tr.name";

pub(crate) async fn connect(config: &ConnectionConfig) -> Result<SqlitePool> {
    if config.database.trim().is_empty() {
        anyhow::bail!("no database file selected");
    }

    // Opening a missing file would silently create an empty database.
    let options = SqliteConnectOptions::new()
        .filename(&config.database)
        .create_if_missing(false)
        // A read-only connection is read-only at the file too, so nothing
        // that slips past the client-side check can write.
        .read_only(config.safety.is_read_only());

    let pool = pool_options()
        .connect_with(options)
        .await
        .with_context(|| format!("could not open {}", config.database))?;
    Ok(pool)
}

/// Write a consistent copy of the database `pool` has open to `to`, a path
/// that must not exist yet: `VACUUM INTO`, which reads one snapshot of what
/// is committed however busy the other connections are.
///
/// `VACUUM INTO` writes a rollback-journal file whatever the source uses, so
/// a source in WAL mode has the copy switched to WAL too: a program on the
/// other end that relies on the mode sticking keeps it.
pub(crate) async fn snapshot(pool: &SqlitePool, to: &std::path::Path) -> Result<()> {
    let path = to.to_string_lossy().into_owned();
    let mut connection = pool.acquire().await?;
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&mut *connection)
        .await?;
    sqlx::query("VACUUM INTO ?")
        .bind(&path)
        .execute(&mut *connection)
        .await
        .context("could not take a snapshot of the database to upload")?;
    drop(connection);

    if mode.eq_ignore_ascii_case("wal") {
        let mut copy = SqliteConnectOptions::new().filename(to).connect().await?;
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&mut copy)
            .await?;
        // Closing the last connection checkpoints and removes the `-wal`,
        // leaving one file to send.
        copy.close().await?;
    }
    Ok(())
}

/// Primary key columns of a table, in key order.
///
/// A `WITHOUT ROWID` table always has a primary key, so this answering with
/// rows is what keeps the `rowid` fallback away from one.
pub(crate) fn primary_key_sql(table: &str) -> String {
    format!(
        "SELECT name FROM pragma_table_info({}) WHERE pk > 0 ORDER BY pk",
        quote_literal(table)
    )
}

/// Columns of a table: name, declared type, nullability, default.
pub(crate) fn columns_sql(table: &str) -> String {
    format!(
        "SELECT name, type, (\"notnull\" = 0), dflt_value \
         FROM pragma_table_info({}) ORDER BY cid",
        quote_literal(table)
    )
}

/// A table's columns as a CSV import needs them, in the same layout as
/// `postgres::import_columns_sql`. `table_xinfo` lists generated columns
/// too (`hidden` 2 or 3); a lone `INTEGER PRIMARY KEY` is the rowid, which
/// SQLite fills in when it is left out.
pub(crate) fn import_columns_sql(table: &str) -> String {
    let table = quote_literal(table);
    format!(
        "SELECT name, type, type, (\"notnull\" = 0), \
         (dflt_value IS NOT NULL OR (pk = 1 AND upper(type) = 'INTEGER' \
           AND (SELECT count(*) FROM pragma_table_info({table}) WHERE pk > 0) = 1)), \
         (hidden IN (2, 3)), (pk > 0) \
         FROM pragma_table_xinfo({table}) ORDER BY cid"
    )
}

/// One row per index: name, its columns in index order, unique?, primary key?
///
/// `pragma_index_info` already returns a column's rows in index order, so
/// nothing here has to ask it to sort itself.
pub(crate) fn indexes_sql(table: &str) -> String {
    format!(
        "SELECT il.name, \
         (SELECT group_concat(ii.name, ',') FROM pragma_index_info(il.name) ii), \
         il.\"unique\", (il.origin = 'pk') \
         FROM pragma_index_list({}) il \
         ORDER BY il.seq",
        quote_literal(table)
    )
}

/// Every column of every user table, for the ER diagram: a stand-in `NULL`
/// schema, table, column, declared type, and `PRI` for a primary-key column
/// (empty otherwise) — the layout the server engines' `ERD_COLUMNS_SQL`
/// share.
pub(crate) const ERD_COLUMNS_SQL: &str = "SELECT NULL, m.name, ti.name, ti.type, \
     CASE WHEN ti.pk > 0 THEN 'PRI' ELSE '' END \
     FROM sqlite_master m JOIN pragma_table_info(m.name) ti \
     WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%' \
     ORDER BY m.name, ti.cid";

/// One row per foreign key: no name (SQLite does not have one, so the caller
/// synthesizes one), local columns, no schema, referenced table/columns
/// (matching order), `ON DELETE`/`ON UPDATE` — already spelled the way every
/// other engine reports them (`CASCADE`, `SET NULL`, ...).
pub(crate) fn foreign_keys_sql(table: &str) -> String {
    format!(
        "SELECT NULL, group_concat(\"from\", ','), NULL, \"table\", \
         group_concat(\"to\", ','), on_delete, on_update \
         FROM pragma_foreign_key_list({}) \
         GROUP BY id ORDER BY id",
        quote_literal(table)
    )
}

pub(crate) fn rows_affected(result: &SqliteQueryResult) -> u64 {
    result.rows_affected()
}

/// The stored SQL a table rebuild reads before it starts: the table's own
/// definition, its explicit indexes and triggers, and every view (the caller
/// keeps the ones that mention the table). Auto-indexes behind a `UNIQUE` or
/// `PRIMARY KEY` constraint have no SQL of their own, so they are left out and
/// rebuilt from the table.
pub(crate) fn master_sql(table: &str) -> String {
    format!(
        "SELECT type, name, sql FROM sqlite_master \
         WHERE sql IS NOT NULL AND (tbl_name = {} OR type = 'view') \
         ORDER BY type, name",
        quote_literal(table)
    )
}

/// Every name the main schema holds — tables, views, indexes, triggers.
pub(crate) const NAMES_SQL: &str = "SELECT name FROM sqlite_master";

/// A view's own `CREATE VIEW` text, as `sqlite_master` stores it.
pub(crate) fn view_definition_sql(name: &str) -> String {
    format!(
        "SELECT sql FROM sqlite_master WHERE type = 'view' AND name = {}",
        quote_literal(name)
    )
}

/// Run the body of a table rebuild as one atomic change.
///
/// The procedure cannot be a plain list of statements: foreign keys have to be
/// off before the transaction starts — SQLite ignores the pragma inside one —
/// the whole rebuild has to run on a single connection, and the foreign keys
/// are re-checked before it commits, so a rebuild that breaks a relationship
/// rolls itself back rather than leaving a half-moved table.
///
/// The connection is closed rather than returned to the pool, so a rebuild
/// cancelled halfway cannot hand back a connection with a transaction still
/// open or foreign keys still off.
pub(crate) async fn rebuild(pool: &SqlitePool, statements: &[String]) -> Result<()> {
    let mut connection = pool
        .acquire()
        .await
        .context("could not take a connection for the table rebuild")?;
    connection.close_on_drop();

    // `PRAGMA foreign_keys` is a no-op inside a transaction, so it is set
    // before one is opened and read first so a connection that never asked for
    // the enforcement does not suddenly turn it on.
    let foreign_keys: bool = sqlx::query_scalar::<_, i64>("PRAGMA foreign_keys")
        .fetch_one(&mut *connection)
        .await
        .map(|value| value != 0)
        .unwrap_or(false);
    if foreign_keys {
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *connection)
            .await
            .context("could not turn foreign keys off for the table rebuild")?;
    }

    // Modern SQLite rewrites every reference to the renamed table, and refuses
    // to when a view that reads the old table has been left dangling by the
    // `DROP TABLE` — which is exactly the state a rebuild passes through. This
    // connection is discarded afterwards, so the setting cannot leak, and the
    // procedure's own recreation of the indexes, triggers, and views is what
    // puts the references back.
    sqlx::query("PRAGMA legacy_alter_table = ON")
        .execute(&mut *connection)
        .await
        .context("could not prepare the table rebuild")?;

    let mut transaction = sqlx::Connection::begin(&mut *connection)
        .await
        .context("could not start the table rebuild's transaction")?;

    for (position, statement) in statements.iter().enumerate() {
        sqlx::query(AssertSqlSafe(statement.clone()))
            .execute(&mut *transaction)
            .await
            .with_context(|| format!("statement {} of {}", position + 1, statements.len()))?;
    }

    let violations = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&mut *transaction)
        .await
        .context("could not check foreign keys after the table rebuild")?;
    if !violations.is_empty() {
        transaction.rollback().await.ok();
        anyhow::bail!(
            "the rebuild would leave {} foreign key relationship{} broken, so it was rolled back",
            violations.len(),
            if violations.len() == 1 { "" } else { "s" }
        );
    }

    transaction
        .commit()
        .await
        .context("could not commit the table rebuild")?;

    if foreign_keys {
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *connection)
            .await
            .ok();
    }
    Ok(())
}

pub(crate) fn cell(row: &SqliteRow, index: usize) -> Cell {
    let Ok(raw) = row.try_get_raw(index) else {
        return None;
    };
    if raw.is_null() {
        return None;
    }
    let type_name = raw.type_info().name().to_string();

    let value = match type_name.as_str() {
        "INTEGER" => decode!(row, index, i64),
        "REAL" => decode!(row, index, f64),
        "BOOLEAN" => row.try_get::<bool, _>(index).ok().map(query::boolean),
        "BLOB" => row
            .try_get::<Vec<u8>, _>(index)
            .ok()
            .and_then(|bytes| query::blob(&bytes)),
        _ => decode!(row, index, String),
    };

    value.or_else(|| query::unsupported(&type_name))
}

/// The raw bytes of one column, for a binary value preview asking for the
/// bytes `cell` only ever summarizes. `Vec<u8>` alone does not tell a NULL
/// apart from an empty value, so the target is `Option<Vec<u8>>`.
pub(crate) fn raw_bytes(row: &SqliteRow, index: usize) -> Option<Vec<u8>> {
    row.try_get::<Option<Vec<u8>>, _>(index).ok().flatten()
}

/// A housekeeping command the SQLite maintenance tab offers: each is one
/// statement, run as it stands, whose rows (if any) are the answer.
///
/// This is a closed list rather than free text so the tab can describe each
/// one and dim the ones that write on a read-only connection; a pragma
/// editor that takes arbitrary names is the longer-term shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Maintenance {
    IntegrityCheck,
    QuickCheck,
    ForeignKeyCheck,
    Optimize,
    Analyze,
    Vacuum,
    WalCheckpoint,
}

impl Maintenance {
    pub const ALL: [Maintenance; 7] = [
        Maintenance::IntegrityCheck,
        Maintenance::QuickCheck,
        Maintenance::ForeignKeyCheck,
        Maintenance::Optimize,
        Maintenance::Analyze,
        Maintenance::Vacuum,
        Maintenance::WalCheckpoint,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Maintenance::IntegrityCheck => "Integrity Check",
            Maintenance::QuickCheck => "Quick Check",
            Maintenance::ForeignKeyCheck => "Foreign Key Check",
            Maintenance::Optimize => "Optimize",
            Maintenance::Analyze => "Analyze",
            Maintenance::Vacuum => "Vacuum",
            Maintenance::WalCheckpoint => "WAL Checkpoint",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Maintenance::IntegrityCheck => {
                "Read the whole file and report corruption; `ok` means none found"
            }
            Maintenance::QuickCheck => {
                "Like the integrity check, but skips verifying index contents"
            }
            Maintenance::ForeignKeyCheck => "List rows whose foreign key points at nothing",
            Maintenance::Optimize => "Refresh query-planner statistics where they have gone stale",
            Maintenance::Analyze => "Rebuild query-planner statistics for every table",
            Maintenance::Vacuum => {
                "Rewrite the file to reclaim free pages; needs free disk space about the size of the database"
            }
            Maintenance::WalCheckpoint => {
                "Move the write-ahead log into the database file and empty it"
            }
        }
    }

    pub fn sql(self) -> &'static str {
        match self {
            Maintenance::IntegrityCheck => "PRAGMA integrity_check",
            Maintenance::QuickCheck => "PRAGMA quick_check",
            Maintenance::ForeignKeyCheck => "PRAGMA foreign_key_check",
            Maintenance::Optimize => "PRAGMA optimize",
            Maintenance::Analyze => "ANALYZE",
            Maintenance::Vacuum => "VACUUM",
            Maintenance::WalCheckpoint => "PRAGMA wal_checkpoint(TRUNCATE)",
        }
    }

    /// Whether the command changes the file. The read-only checks still run
    /// on a read-only connection; the rest are dimmed there. `PRAGMA
    /// optimize` reads as a plain pragma to the statement classifier, so this
    /// is the list that says otherwise.
    pub fn writes(self) -> bool {
        match self {
            Maintenance::IntegrityCheck
            | Maintenance::QuickCheck
            | Maintenance::ForeignKeyCheck => false,
            Maintenance::Optimize
            | Maintenance::Analyze
            | Maintenance::Vacuum
            | Maintenance::WalCheckpoint => true,
        }
    }
}
