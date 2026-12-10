//! MySQL / MariaDB driver.

use anyhow::Result;
use sqlx::mysql::{MySqlConnectOptions, MySqlPool, MySqlQueryResult, MySqlRow, MySqlSslMode};
use sqlx::{AssertSqlSafe, Executor, Row, TypeInfo, ValueRef};

use super::config::Engine;
use super::query::{self, Cell};
use super::sql::{quote_identifier, quote_literal_for};
use super::{ConnectionConfig, SslConfig, SslMode, decode, pool_options};

/// Schemas double as databases in MySQL; the server's own are hidden.
pub(crate) const DATABASES_SQL: &str = "SELECT schema_name FROM information_schema.schemata \
     WHERE schema_name NOT IN ('information_schema', 'performance_schema', 'mysql', 'sys') \
     ORDER BY schema_name";

pub(crate) const OBJECTS_SQL: &str = "SELECT table_schema, table_name, table_type \
     FROM information_schema.tables WHERE table_schema = DATABASE() ORDER BY table_name";

/// The object, routine, and column listings scoped to a bound database name
/// instead of `DATABASE()`, for reading another database's schema without
/// switching to it. Completion only needs these three: indexes and triggers
/// never complete anything.
pub(crate) const OBJECTS_FOR_DB_SQL: &str = "SELECT table_schema, table_name, table_type \
     FROM information_schema.tables WHERE table_schema = ? ORDER BY table_name";

pub(crate) const ROUTINES_FOR_DB_SQL: &str = "SELECT r.routine_schema, r.routine_name, r.routine_type, \
     (SELECT GROUP_CONCAT(p.dtd_identifier ORDER BY p.ordinal_position SEPARATOR ', ') \
      FROM information_schema.parameters p \
      WHERE p.specific_schema = r.routine_schema \
        AND p.specific_name = r.specific_name \
        AND p.ordinal_position > 0) \
     FROM information_schema.routines r \
     WHERE r.routine_schema = ? ORDER BY r.routine_name";

pub(crate) const COLUMNS_FOR_DB_SQL: &str = "SELECT c.table_schema, c.table_name, t.table_type, \
     c.column_name, c.column_type \
     FROM information_schema.columns c \
     JOIN information_schema.tables t \
       ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
     WHERE c.table_schema = ? \
     ORDER BY c.table_name, c.ordinal_position";

/// Every other connection to the server, longest-running first — this
/// connection's own is left out. `info` (the running statement, if any) is
/// truncated by the server unless `performance_schema` carries the full text,
/// which this does not read.
pub(crate) const PROCESSES_SQL: &str = "SELECT id, user, host, db, command, time, state, info \
     FROM information_schema.processlist \
     WHERE id <> CONNECTION_ID() \
     ORDER BY time DESC";

/// Every server variable, with the "Changed" column the last one for
/// `ui::server_variables` to find by position — `yes` unless
/// `performance_schema.variables_info` says the running value is still the
/// one compiled in.
pub(crate) const VARIABLES_SQL: &str = "SELECT v.VARIABLE_NAME, v.VARIABLE_VALUE, i.VARIABLE_SOURCE, \
     CASE WHEN i.VARIABLE_SOURCE = 'COMPILED' THEN '' ELSE 'yes' END AS changed \
     FROM performance_schema.global_variables v \
     JOIN performance_schema.variables_info i ON v.VARIABLE_NAME = i.VARIABLE_NAME \
     ORDER BY v.VARIABLE_NAME";

/// The connection's basic facts, in one row: the server version, the
/// database this connection is bound to, and that database's size — the
/// sum of its tables' data and index lengths. The uptime and connection
/// count come separately, from `SHOW GLOBAL STATUS`, since they are status
/// variables rather than something a `SELECT` can reach.
pub(crate) const CONNECTION_INFO_SQL: &str = "SELECT VERSION(), DATABASE(), \
     (SELECT COALESCE(SUM(data_length + index_length), 0) \
      FROM information_schema.tables WHERE table_schema = DATABASE())";

/// Every user on the server and the host it may connect from. Reading
/// `mysql.user` needs the `SELECT` privilege on it; without that the user
/// management tab reports the server's refusal instead of a list.
pub(crate) const USERS_SQL: &str = "SELECT user AS name, host FROM mysql.user ORDER BY user, host";

/// Whether `performance_schema` is on — it is a compile-time-default-on
/// server variable that cannot be flipped at runtime, and the digest table
/// it feeds is empty without it.
pub(crate) const DIGEST_AVAILABLE_SQL: &str = "SHOW VARIABLES LIKE 'performance_schema'";

/// The digest itself, worst average time first. `*_timer_wait` columns are
/// picoseconds, so `/ 1000000000.0` gives milliseconds.
pub(crate) const DIGEST_SQL: &str = "SELECT digest_text, count_star, \
     round(sum_timer_wait / 1000000000.0, 2) AS total_time_ms, \
     round(avg_timer_wait / 1000000000.0, 2) AS avg_time_ms, sum_rows_examined \
     FROM performance_schema.events_statements_summary_by_digest \
     WHERE digest_text IS NOT NULL \
     ORDER BY avg_timer_wait DESC LIMIT 200";

/// Stored functions and procedures in the current database, with the parameter
/// types that tell one signature from another. MySQL has no sequences. A
/// function's return value is a row in `parameters` at position 0, so the
/// subquery counts from 1 and a routine of no arguments comes back NULL.
pub(crate) const ROUTINES_SQL: &str = "SELECT r.routine_schema, r.routine_name, r.routine_type, \
     (SELECT GROUP_CONCAT(p.dtd_identifier ORDER BY p.ordinal_position SEPARATOR ', ') \
      FROM information_schema.parameters p \
      WHERE p.specific_schema = r.routine_schema \
        AND p.specific_name = r.specific_name \
        AND p.ordinal_position > 0) \
     FROM information_schema.routines r \
     WHERE r.routine_schema = DATABASE() ORDER BY r.routine_name";

/// Every column in the current database, for the catalog search: owning
/// database, owning table, whether that object is a view, column name, and the
/// full type spec [`columns_sql`] produces for one table.
pub(crate) const CATALOG_COLUMNS_SQL: &str = "SELECT c.table_schema, c.table_name, t.table_type, \
     c.column_name, c.column_type \
     FROM information_schema.columns c \
     JOIN information_schema.tables t \
       ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
     WHERE c.table_schema = DATABASE() \
     ORDER BY c.table_name, c.ordinal_position";

/// Every index in the current database: owning database, owning table, index
/// name, and its columns in index order. The kind is always a table, but it
/// rides along so every catalog row has the same five fields.
pub(crate) const CATALOG_INDEXES_SQL: &str = "SELECT table_schema, table_name, 'BASE TABLE', index_name, \
     GROUP_CONCAT(column_name ORDER BY seq_in_index SEPARATOR ', ') \
     FROM information_schema.statistics \
     WHERE table_schema = DATABASE() \
     GROUP BY table_schema, table_name, index_name \
     ORDER BY table_name, index_name";

/// Every trigger in the current database: owning database, owning table,
/// trigger name, and when it fires.
pub(crate) const CATALOG_TRIGGERS_SQL: &str = "SELECT trigger_schema, event_object_table, 'BASE TABLE', trigger_name, \
     CONCAT(action_timing, ' ', event_manipulation) \
     FROM information_schema.triggers \
     WHERE trigger_schema = DATABASE() \
     ORDER BY event_object_table, trigger_name";

pub(crate) async fn connect(
    config: &ConnectionConfig,
    password: Option<&str>,
) -> Result<MySqlPool> {
    let options = options(config, password);

    let mut pool_options = pool_options();

    // MySQL has no connect option for either setting, so every connection the
    // pool opens is told as it comes up.
    //
    // A read-only connection is read-only at the server too: the client-side
    // check in `Connection::refuse_write` only speaks for statements it can
    // recognise.
    let read_only = config.safety.is_read_only();
    let timeout = config.statement_timeout.filter(|&seconds| seconds > 0);
    if read_only || timeout.is_some() {
        pool_options =
            pool_options.after_connect(move |connection: &mut sqlx::MySqlConnection, _| {
                Box::pin(async move {
                    if read_only {
                        connection
                            .execute("SET SESSION TRANSACTION READ ONLY")
                            .await?;
                    }
                    if let Some(seconds) = timeout {
                        set_statement_timeout(connection, seconds).await;
                    }
                    Ok(())
                })
            });
    }

    let pool = pool_options.connect_with(options).await?;
    Ok(pool)
}

/// The driver's mode for one of ours. MySQL names the last one "verify
/// identity", which is what `VerifyFull` means.
fn ssl_mode(mode: SslMode) -> MySqlSslMode {
    match mode {
        SslMode::Disable => MySqlSslMode::Disabled,
        SslMode::Prefer => MySqlSslMode::Preferred,
        SslMode::Require => MySqlSslMode::Required,
        SslMode::VerifyCa => MySqlSslMode::VerifyCa,
        SslMode::VerifyFull => MySqlSslMode::VerifyIdentity,
    }
}

/// What `connect` hands the driver, apart from the pool, so the mapping from
/// a saved connection can be checked without a server.
fn options(config: &ConnectionConfig, password: Option<&str>) -> MySqlConnectOptions {
    let mut options = MySqlConnectOptions::new()
        .host(&config.host)
        .port(config.port)
        .username(&config.username);

    if !config.database.is_empty() {
        options = options.database(&config.database);
    }
    if let Some(password) = password {
        options = options.password(password);
    }

    let ssl = &config.ssl;
    options = options.ssl_mode(ssl_mode(ssl.mode));
    if ssl.mode.uses_files() {
        if let Some(path) = SslConfig::path(&ssl.ca_cert) {
            options = options.ssl_ca(path);
        }
        if let Some(path) = SslConfig::path(&ssl.client_cert) {
            options = options.ssl_client_cert(path);
        }
        if let Some(path) = SslConfig::path(&ssl.client_key) {
            options = options.ssl_client_key(path);
        }
    }
    options
}

/// Limit how long one statement may run on `connection`.
///
/// MySQL spells it `max_execution_time`, in milliseconds, and applies it to
/// `SELECT` only; MariaDB has no such variable and spells it
/// `max_statement_time`, in seconds, for every statement. A server with
/// neither (MySQL before 5.7.8) is left without a limit rather than refused
/// a connection over a setting that is only a guard.
async fn set_statement_timeout(connection: &mut sqlx::MySqlConnection, seconds: u32) {
    let mysql = format!(
        "SET SESSION max_execution_time = {}",
        u64::from(seconds) * 1000
    );
    if sqlx::raw_sql(AssertSqlSafe(mysql))
        .execute(&mut *connection)
        .await
        .is_ok()
    {
        return;
    }
    let mariadb = format!("SET SESSION max_statement_time = {seconds}");
    let _ = sqlx::raw_sql(AssertSqlSafe(mariadb))
        .execute(&mut *connection)
        .await;
}

/// Primary key columns of a table in the current database, in key order.
pub(crate) fn primary_key_sql(table: &str) -> String {
    format!(
        "SELECT kcu.column_name FROM information_schema.table_constraints tc \
         JOIN information_schema.key_column_usage kcu \
         ON kcu.constraint_name = tc.constraint_name \
         AND kcu.table_schema = tc.table_schema \
         AND kcu.table_name = tc.table_name \
         WHERE tc.constraint_type = 'PRIMARY KEY' \
         AND tc.table_schema = DATABASE() AND tc.table_name = {} \
         ORDER BY kcu.ordinal_position",
        quote_literal_for(Engine::MySql, table)
    )
}

/// Primary key columns of `table` in `schema` — the current database when
/// `None` — in key order.
pub(crate) fn primary_key_in_sql(schema: Option<&str>, table: &str) -> String {
    let schema = match schema {
        Some(schema) => quote_literal_for(Engine::MySql, schema),
        None => "DATABASE()".to_string(),
    };
    format!(
        "SELECT kcu.column_name FROM information_schema.table_constraints tc \
         JOIN information_schema.key_column_usage kcu \
         ON kcu.constraint_name = tc.constraint_name \
         AND kcu.table_schema = tc.table_schema \
         AND kcu.table_name = tc.table_name \
         WHERE tc.constraint_type = 'PRIMARY KEY' \
         AND tc.table_schema = {schema} AND tc.table_name = {} \
         ORDER BY kcu.ordinal_position",
        quote_literal_for(Engine::MySql, table)
    )
}

/// InnoDB's row estimate for a table in the current database, from its
/// statistics; `NULL` for a view.
pub(crate) fn estimated_rows_sql(table: &str) -> String {
    format!(
        "SELECT table_rows FROM information_schema.tables \
         WHERE table_schema = DATABASE() AND table_name = {}",
        quote_literal_for(Engine::MySql, table)
    )
}

/// Columns of a table in the current database: name, full type spec (as
/// `COLUMN_TYPE` already spells it, e.g. `varchar(255)`), nullability,
/// default, then the four MySQL-only properties `schema::parse_columns`
/// reads into `ColumnDef::mysql_extra` — a full restate (`MODIFY`/`CHANGE
/// COLUMN`) has to fold these back in itself, since MySQL has no narrower way
/// to change one property of a column.
pub(crate) fn columns_sql(table: &str) -> String {
    format!(
        "SELECT column_name, column_type, (is_nullable = 'YES'), column_default, \
         extra, collation_name, column_comment, generation_expression \
         FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name = {} \
         ORDER BY ordinal_position",
        quote_literal_for(Engine::MySql, table)
    )
}

/// A table's columns as a CSV import needs them, in the same layout as
/// `postgres::import_columns_sql` (the cast type is the declared one: MySQL
/// casts nothing on the way in).
pub(crate) fn import_columns_sql(table: &str) -> String {
    format!(
        "SELECT column_name, column_type, column_type, (is_nullable = 'YES'), \
         (column_default IS NOT NULL OR extra LIKE '%auto_increment%'), \
         (COALESCE(generation_expression, '') <> ''), (column_key = 'PRI') \
         FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name = {} \
         ORDER BY ordinal_position",
        quote_literal_for(Engine::MySql, table)
    )
}

/// The storage engine of a table, to tell whether a rollback undoes a write
/// to it (MyISAM ignores one).
pub(crate) fn storage_engine_sql(table: &str) -> String {
    format!(
        "SELECT engine FROM information_schema.tables \
         WHERE table_schema = DATABASE() AND table_name = {}",
        quote_literal_for(Engine::MySql, table)
    )
}

/// One row per index: name, its columns in index order, unique?, primary key?
/// (`PRIMARY` is MySQL's fixed name for the primary key's own index.)
pub(crate) fn indexes_sql(table: &str) -> String {
    format!(
        "SELECT index_name, \
         GROUP_CONCAT(column_name ORDER BY seq_in_index SEPARATOR ','), \
         (non_unique = 0), (index_name = 'PRIMARY') \
         FROM information_schema.statistics \
         WHERE table_schema = DATABASE() AND table_name = {} \
         GROUP BY index_name, non_unique \
         ORDER BY index_name",
        quote_literal_for(Engine::MySql, table)
    )
}

/// One row per foreign key: name, local columns, referenced schema/table/
/// columns (matching order), `ON DELETE`/`ON UPDATE`.
pub(crate) fn foreign_keys_sql(table: &str) -> String {
    format!(
        "SELECT kcu.constraint_name, \
         GROUP_CONCAT(kcu.column_name ORDER BY kcu.ordinal_position SEPARATOR ','), \
         kcu.referenced_table_schema, kcu.referenced_table_name, \
         GROUP_CONCAT(kcu.referenced_column_name ORDER BY kcu.ordinal_position SEPARATOR ','), \
         rc.delete_rule, rc.update_rule \
         FROM information_schema.key_column_usage kcu \
         JOIN information_schema.referential_constraints rc \
           ON rc.constraint_name = kcu.constraint_name \
           AND rc.constraint_schema = kcu.constraint_schema \
         WHERE kcu.table_schema = DATABASE() AND kcu.table_name = {} \
           AND kcu.referenced_table_name IS NOT NULL \
         GROUP BY kcu.constraint_name, kcu.referenced_table_schema, \
           kcu.referenced_table_name, rc.delete_rule, rc.update_rule \
         ORDER BY kcu.constraint_name",
        quote_literal_for(Engine::MySql, table)
    )
}

/// A view's `CREATE VIEW` statement, reassembled from the stored `SELECT`
/// body in `information_schema.VIEWS`.
pub(crate) fn view_definition_sql(name: &str) -> String {
    format!(
        "SELECT CONCAT('CREATE VIEW ', {}, ' AS ', view_definition) \
         FROM information_schema.views \
         WHERE table_schema = DATABASE() AND table_name = {}",
        quote_identifier(name, Engine::MySql),
        quote_literal_for(Engine::MySql, name)
    )
}

/// Every column of every base table in the current database, for the ER
/// diagram: a `NULL` schema (tables are matched schema-less here), table,
/// column, full type, and `column_key`, which is `PRI` for a primary-key
/// column.
pub(crate) const ERD_COLUMNS_SQL: &str = "SELECT NULL, c.table_name, c.column_name, \
     c.column_type, c.column_key \
     FROM information_schema.columns c \
     JOIN information_schema.tables t \
       ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
     WHERE c.table_schema = DATABASE() AND t.table_type = 'BASE TABLE' \
     ORDER BY c.table_name, c.ordinal_position";

/// Every foreign key in the current database: the local table first (no
/// local schema column on this engine — the leading `NULL` keeps the column
/// layout identical to [`ALL_FOREIGN_KEYS_SQL`]'s Postgres sibling), then
/// the per-table columns [`foreign_keys_sql`] returns. The ER diagram reads
/// the whole graph in one query instead of one per table.
pub(crate) const ALL_FOREIGN_KEYS_SQL: &str = "SELECT NULL, kcu.table_name, \
     kcu.constraint_name, \
     GROUP_CONCAT(kcu.column_name ORDER BY kcu.ordinal_position SEPARATOR ','), \
     kcu.referenced_table_schema, kcu.referenced_table_name, \
     GROUP_CONCAT(kcu.referenced_column_name ORDER BY kcu.ordinal_position SEPARATOR ','), \
     rc.delete_rule, rc.update_rule \
     FROM information_schema.key_column_usage kcu \
     JOIN information_schema.referential_constraints rc \
       ON rc.constraint_name = kcu.constraint_name \
       AND rc.constraint_schema = kcu.constraint_schema \
     WHERE kcu.table_schema = DATABASE() AND kcu.referenced_table_name IS NOT NULL \
     GROUP BY kcu.table_name, kcu.constraint_name, kcu.referenced_table_schema, \
       kcu.referenced_table_name, rc.delete_rule, rc.update_rule \
     ORDER BY kcu.table_name, kcu.constraint_name";

/// The warnings and notes the last statement on this connection produced,
/// as rows of (`Level`, `Code`, `Message`). `SHOW WARNINGS` is per-session,
/// so it only answers for a statement run on the same connection — the
/// query tab's pinned one — and never for a pool read, where another
/// connection would answer for a different session. The statement itself
/// does not generate warnings, so reading it does not clear the list it
/// reports.
pub(crate) const SHOW_WARNINGS_SQL: &str = "SHOW WARNINGS";

pub(crate) fn rows_affected(result: &MySqlQueryResult) -> u64 {
    result.rows_affected()
}

/// Whether `error` is MySQL refusing a statement over the prepared protocol
/// (error 1295) — `BEGIN`, `SAVEPOINT`, `LOCK TABLES`, `USE`, and the like,
/// which only the text protocol accepts.
pub(crate) fn unpreparable(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<sqlx::Error>()
        .and_then(|error| error.as_database_error())
        .and_then(|error| error.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>())
        .is_some_and(|error| error.number() == 1295)
}

pub(crate) fn cell(row: &MySqlRow, index: usize) -> Cell {
    let Ok(raw) = row.try_get_raw(index) else {
        return None;
    };
    if raw.is_null() {
        return None;
    }
    let type_name = raw.type_info().name().to_string();

    let value = match type_name.as_str() {
        "BOOLEAN" | "TINYINT" => decode!(row, index, i8).or_else(|| decode!(row, index, u8)),
        "TINYINT UNSIGNED" => decode!(row, index, u8),
        "SMALLINT" => decode!(row, index, i16),
        "SMALLINT UNSIGNED" => decode!(row, index, u16),
        "INT" | "MEDIUMINT" => decode!(row, index, i32),
        "INT UNSIGNED" | "MEDIUMINT UNSIGNED" => decode!(row, index, u32),
        "BIGINT" => decode!(row, index, i64),
        "BIGINT UNSIGNED" => decode!(row, index, u64),
        "FLOAT" => decode!(row, index, f32),
        "DOUBLE" => decode!(row, index, f64),
        "DECIMAL" => decode!(row, index, sqlx::types::BigDecimal),
        "JSON" => decode!(row, index, sqlx::types::JsonValue),
        // MySQL temporal columns still decode through chrono (via sqlx's
        // re-export; chrono is not a direct dependency): sqlx 0.9 has
        // no jiff support, and jiff-sqlx covers Postgres and SQLite only,
        // so there is no jiff decode for these. The values are formatted
        // immediately, so chrono never escapes this function.
        "DATE" => decode!(row, index, sqlx::types::chrono::NaiveDate),
        "YEAR" => decode!(row, index, u16),
        // A `BIT(n)` is shown as its digits rather than as a number, which is
        // also what `typed_placeholder` converts back on the way in — MySQL
        // reads a string bound to a `BIT` column as raw bytes otherwise.
        "BIT" => row
            .try_get::<u64, _>(index)
            .ok()
            .map(|bits| format!("{bits:b}")),
        "DATETIME" => decode!(row, index, sqlx::types::chrono::NaiveDateTime),
        // A `TIMESTAMP` only decodes through an offset-aware type, but the
        // server sends the same wall clock a `DATETIME` would, so the two are
        // shown alike rather than labelled with an offset the server never
        // gave.
        "TIMESTAMP" => row
            .try_get::<sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>, _>(index)
            .ok()
            .map(|value| value.naive_utc().to_string()),
        // `TIME` is a signed span of up to 838 hours, so it only falls back to
        // the driver's own type when it is outside a clock time.
        "TIME" => decode!(row, index, sqlx::types::chrono::NaiveTime)
            .or_else(|| decode!(row, index, sqlx::mysql::types::MySqlTime)),
        // MySQL sets the wire protocol's BINARY column flag — which this
        // display name is derived from — for any `_bin` collation, not just
        // the true binary charset. So text columns using a `_bin` collation
        // (MySQL 8's information_schema identifier columns, for one) land
        // here too. sqlx's own `Type<MySql>::compatible` for `String`
        // already checks the real collation rather than this flag, so defer
        // to that: try a String decode first and only fall back to a
        // byte-count summary when it's genuinely not text.
        // https://github.com/launchbadge/sqlx/issues/3387
        "BLOB" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" | "BINARY" | "VARBINARY" => {
            decode!(row, index, String).or_else(|| {
                row.try_get::<Vec<u8>, _>(index)
                    .ok()
                    .and_then(|bytes| query::blob(&bytes))
            })
        }
        _ => decode!(row, index, String),
    };

    value.or_else(|| query::unsupported(&type_name))
}

/// The raw bytes of one column, for a binary value preview asking for the
/// bytes `cell` only ever summarizes. `Vec<u8>` alone does not tell a NULL
/// apart from an empty value, so the target is `Option<Vec<u8>>`.
pub(crate) fn raw_bytes(row: &MySqlRow, index: usize) -> Option<Vec<u8>> {
    row.try_get::<Option<Vec<u8>>, _>(index).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssl(mode: SslMode) -> ConnectionConfig {
        ConnectionConfig {
            ssl: SslConfig {
                mode,
                ca_cert: "/etc/zippa/ca.pem".into(),
                client_cert: "/etc/zippa/client.pem".into(),
                client_key: "/etc/zippa/client.key".into(),
            },
            ..ConnectionConfig::new(Engine::MySql)
        }
    }

    #[test]
    fn every_ssl_mode_reaches_the_driver() {
        for (mode, expected) in [
            (SslMode::Disable, "Disabled"),
            (SslMode::Prefer, "Preferred"),
            (SslMode::Require, "Required"),
            (SslMode::VerifyCa, "VerifyCa"),
            (SslMode::VerifyFull, "VerifyIdentity"),
        ] {
            let options = options(&ssl(mode), None);
            assert_eq!(format!("{:?}", options.get_ssl_mode()), expected);
        }
    }

    #[test]
    fn certificate_files_are_passed_only_when_encrypting() {
        let verify = format!("{:?}", options(&ssl(SslMode::VerifyCa), None));
        for file in ["ca.pem", "client.pem", "client.key"] {
            assert!(verify.contains(file), "{file} missing from {verify}");
        }
        for mode in [SslMode::Disable, SslMode::Prefer] {
            let plain = format!("{:?}", options(&ssl(mode), None));
            assert!(!plain.contains("/etc/zippa"), "{plain}");
        }
    }
}
