//! A live connection to one database, and the shared query path behind it.
//!
//! [`Connection`] owns the engine-specific pool and dispatches on it into the
//! generic [`fetch_all`]/[`execute_with`] helpers, which work over any
//! `sqlx::Database`. Everything engine-specific — pool setup, the SQL that
//! lists databases and objects, decoding a row cell — lives in the sibling
//! `postgres` / `mysql` / `sqlite` modules.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use sqlx::Either;
use sqlx::{
    AssertSqlSafe, Column, ColumnIndex, Database, Decode, Encode, Executor, IntoArguments, Row,
    SqlSafeStr, Type, TypeInfo, postgres::PgColumn,
};

use super::catalog::{Catalog, CatalogEntry, CatalogKind, MAX_ENTRIES};
use super::config::{ConnectionConfig, Engine};
use super::dedicated::Dedicated;
use super::erd::{ErdColumn, ErdRelation, ErdTable};
use super::import::{self, Dialect, ImportProgress, ImportRequest, ImportSummary};
use super::plan::{self, Explained, Plan};
use super::query::{Cell, ColumnSource, QueryMessage, QueryResult};
use super::query_log::{LoggedQuery, QueryLog, QueryOutcome, QuerySource};
use super::remote::{RemoteFile, Upload};
use super::result_edit::{self, Editability};
use super::tunnel::Tunnel;
use super::{erd, health, mysql, postgres, quote_identifier, quote_literal, sqlite, statement};

/// Connections kept for the app's own reads and writes — the sidebar, table
/// views, the structure tab — however many query tabs hold one of their own.
pub(crate) const POOL_SIZE: u32 = 5;

/// How many query tabs of one connection can each hold a pinned connection
/// (see [`PinnedConnection`](super::PinnedConnection)). The pool is opened
/// with room for these on top of [`POOL_SIZE`], so query tabs can never take
/// the connections the rest of the app needs.
pub(crate) const PINNED_MAX: u32 = 8;

/// The most connections one pool opens.
pub(crate) const POOL_MAX: u32 = POOL_SIZE + PINNED_MAX;

/// Pool settings every engine shares: the size, and how long a statement
/// waits for a free connection (see [`health::ACQUIRE_TIMEOUT`]).
pub(crate) fn pool_options<DB: Database>() -> sqlx::pool::PoolOptions<DB> {
    sqlx::pool::PoolOptions::new()
        .max_connections(POOL_MAX)
        .acquire_timeout(health::ACQUIRE_TIMEOUT)
}

/// An engine-specific connection pool.
#[derive(Debug)]
enum Pool {
    Postgres(sqlx::PgPool),
    MySql(sqlx::MySqlPool),
    Sqlite(sqlx::SqlitePool),
}

/// A table or view reported by the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseObject {
    /// Schema the object lives in. `None` for engines without schemas.
    pub schema: Option<String>,
    pub name: String,
    pub kind: ObjectKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObjectKind {
    Table,
    View,
}

/// A function, procedure or sequence reported by the server.
///
/// Kept apart from [`DatabaseObject`]: those are what a tab can open and a
/// query can select from, and these are not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObject {
    /// Schema the object lives in. `None` for engines without schemas.
    pub schema: Option<String>,
    pub name: String,
    /// Argument types, so overloads of one function can be told apart.
    pub arguments: Option<String>,
    pub kind: StoredKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredKind {
    Function,
    Procedure,
    Sequence,
}

impl StoredObject {
    /// Name as shown in the sidebar: schema-qualified when the schema adds
    /// something, with the argument types of a routine after it.
    pub fn label(&self) -> String {
        let name = qualified(self.schema.as_deref(), &self.name);
        match &self.arguments {
            Some(arguments) => format!("{name}({arguments})"),
            None => name,
        }
    }
}

impl DatabaseObject {
    /// Name as shown in the sidebar, qualified only when the schema adds
    /// something the user cannot already see.
    pub fn label(&self) -> String {
        qualified(self.schema.as_deref(), &self.name)
    }
}

/// `schema.name`, or the bare name when there is no schema to show.
fn qualified(schema: Option<&str>, name: &str) -> String {
    match schema {
        Some(schema) => format!("{schema}.{name}"),
        None => name.to_string(),
    }
}

/// How the rows of a table can be addressed by a generated `UPDATE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKey {
    /// Primary key columns, in key order. Already part of `select *`.
    Columns(Vec<String>),
    /// The engine's own row identifier, selected alongside the row because
    /// `select *` does not include it: `rowid` on SQLite, `ctid` on Postgres.
    RowId(&'static str),
    /// The rows cannot be addressed; the reason is shown to the user.
    Unavailable(&'static str),
}

impl RowKey {
    pub fn is_available(&self) -> bool {
        !matches!(self, RowKey::Unavailable(_))
    }
}

/// A live connection to one database.
#[derive(Debug)]
pub struct Connection {
    pub config: ConnectionConfig,
    /// Kept in memory so switching databases can reopen the pool without
    /// asking the user for the password again. Never written to disk.
    password: Option<String>,
    pool: Pool,
    /// Postgres only: how many raw units of a `money` value make up one whole
    /// one, probed once per connection by [`postgres::money_scale`] rather
    /// than assumed — `money` scales by `lc_monetary`'s fraction-digit count,
    /// which is not always two. Unused, left at the default, on the other
    /// engines.
    money_scale: i64,
    /// Every statement sent through this connection's own pool, for the
    /// console pane. `import_dump`/`rebuild_table` run on a dedicated
    /// connection outside it and are not recorded here.
    query_log: QueryLog,
    /// One permit per query tab allowed to hold a pinned connection.
    pinned: Arc<tokio::sync::Semaphore>,
    /// The SSH tunnel the pool connects through, if the connection has one.
    /// Shared with a connection [`with_database`](Self::with_database) opens
    /// on the same server, so switching database does not sign in again;
    /// the tunnel closes when the last of them goes.
    tunnel: Option<Arc<Tunnel>>,
    /// The SSH password or key passphrase, kept in memory (like `password`)
    /// so a reconnect can open a fresh tunnel when the jump host dropped the
    /// old one. Never written to disk.
    ssh_secret: Option<String>,
    /// For a SQLite file on an SSH host: the local copy the pool has open,
    /// and the way back to the server. Shared with a connection
    /// [`with_database`](Self::with_database) opens, so a reconnect keeps
    /// the copy and whatever was written to it.
    remote: Option<Arc<RemoteFile>>,
}

/// The secrets a connection is opened with: read from the keychain, or typed
/// into the connection editor. Kept in memory only, and never printed.
#[derive(Clone, Default)]
pub struct Credentials {
    /// The database password.
    pub password: Option<String>,
    /// The SSH password or key passphrase, for a connection with a tunnel.
    pub ssh: Option<String>,
}

impl Connection {
    /// Open a pool and verify it by acquiring one connection: the shorthand
    /// tests use for a connection with no tunnel.
    #[cfg(test)]
    pub async fn open(config: ConnectionConfig, password: Option<String>) -> Result<Self> {
        Self::open_with(
            config,
            Credentials {
                password,
                ssh: None,
            },
        )
        .await
    }

    /// Open a pool and verify it by acquiring one connection, first opening
    /// the SSH tunnel the connection is configured with, if any.
    pub async fn open_with(config: ConnectionConfig, credentials: Credentials) -> Result<Self> {
        let tunnel = Self::tunnel(&config, credentials.ssh.as_deref()).await?;
        let remote = Self::remote_file(&config, credentials.ssh.clone()).await?;
        Self::open_through(config, credentials, tunnel, remote).await
    }

    /// Download the SQLite file `config` names from its SSH host, or `None`
    /// for a file that is local (or a server engine, which tunnels instead).
    async fn remote_file(
        config: &ConnectionConfig,
        secret: Option<String>,
    ) -> Result<Option<Arc<RemoteFile>>> {
        if !config.ssh.enabled || !config.engine.is_file_based() {
            return Ok(None);
        }
        let remote = RemoteFile::download(&config.ssh, secret, &config.database).await?;
        Ok(Some(Arc::new(remote)))
    }

    /// Open the tunnel `config` asks for, or `None` when it asks for none.
    async fn tunnel(
        config: &ConnectionConfig,
        secret: Option<&str>,
    ) -> Result<Option<Arc<Tunnel>>> {
        if !config.ssh.enabled || config.engine.is_file_based() {
            return Ok(None);
        }
        let tunnel = Tunnel::open(&config.ssh, secret, &config.host, config.port).await?;
        Ok(Some(Arc::new(tunnel)))
    }

    /// Open the pool, pointed at `tunnel`'s loopback port when there is one.
    async fn open_through(
        config: ConnectionConfig,
        credentials: Credentials,
        tunnel: Option<Arc<Tunnel>>,
        remote: Option<Arc<RemoteFile>>,
    ) -> Result<Self> {
        let Credentials {
            password,
            ssh: ssh_secret,
        } = credentials;
        // The driver is told the tunnel's end; `config` keeps the host as the
        // jump host sees it, which is what the user saved and what is shown.
        let mut target = config.clone();
        if let Some(tunnel) = &tunnel {
            target.host = "127.0.0.1".into();
            target.port = tunnel.local_port();
        }
        // Likewise a remote file: the pool opens the local copy, while
        // `config` keeps the path on the server.
        if let Some(remote) = &remote {
            target.database = remote.local_path().to_string_lossy().into_owned();
        }
        let password = password.as_deref();
        let pool = match config.engine {
            Engine::Postgres => Pool::Postgres(postgres::connect(&target, password).await?),
            Engine::MySql => Pool::MySql(mysql::connect(&target, password).await?),
            Engine::Sqlite => Pool::Sqlite(sqlite::connect(&target).await?),
        };
        if let Some(remote) = &remote {
            remote.settle();
        }
        let money_scale = match &pool {
            Pool::Postgres(pool) => postgres::money_scale(pool).await,
            Pool::MySql(_) | Pool::Sqlite(_) => postgres::DEFAULT_MONEY_SCALE,
        };
        Ok(Self {
            config,
            password: password.map(str::to_string),
            pool,
            money_scale,
            query_log: QueryLog::default(),
            pinned: Arc::new(tokio::sync::Semaphore::new(PINNED_MAX as usize)),
            tunnel,
            ssh_secret,
            remote,
        })
    }

    /// A slot for one more query tab to hold a connection of its own, or an
    /// error that says how to free one rather than a run that waits for one.
    pub(crate) fn pinned_permit(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        self.pinned.clone().try_acquire_owned().map_err(|_| {
            anyhow::anyhow!(
                "too many query tabs are holding connections ({PINNED_MAX}). Close one to \
                 open another."
            )
        })
    }

    /// Ask the server to stop the statement session `backend` is running —
    /// `pg_cancel_backend` or `KILL QUERY` — for a query tab cancelling its
    /// own run. Not a write, so a read-only connection may send it too.
    pub(crate) async fn cancel_backend(&self, backend: u64) -> Result<()> {
        match &self.pool {
            Pool::Postgres(pool) => {
                sqlx::query("SELECT pg_cancel_backend($1)")
                    .bind(backend as i64)
                    .execute(pool)
                    .await?;
            }
            // `KILL` takes no bound parameter (see `kill_process`); the id is
            // a number the server gave us.
            Pool::MySql(pool) => {
                sqlx::raw_sql(AssertSqlSafe(format!("KILL QUERY {backend}")))
                    .execute(pool)
                    .await?;
            }
            Pool::Sqlite(_) => {}
        }
        Ok(())
    }

    /// Every statement this connection has sent through its own pool, oldest
    /// first, for a console pane to show.
    pub fn query_log(&self) -> &QueryLog {
        &self.query_log
    }

    /// The database this connection is bound to.
    pub fn database(&self) -> &str {
        &self.config.database
    }

    /// The password held in memory for this connection, if one was supplied.
    /// For a dump tool's environment only — never printed, never logged.
    pub(crate) fn stored_password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    /// The host and port a dump tool should connect to: the SSH tunnel's
    /// loopback end when the connection runs through one, the saved host
    /// and port otherwise. The config keeps the host as the jump host sees
    /// it, which is not where the tool can reach the server from.
    pub(crate) fn server_endpoint(&self) -> (String, u16) {
        match &self.tunnel {
            Some(tunnel) => ("127.0.0.1".to_string(), tunnel.local_port()),
            None => (self.config.host.clone(), self.config.port),
        }
    }

    /// Open a second connection to `database` on the same server.
    ///
    /// Neither engine can move an existing pool to another database, so this
    /// reopens one; the caller closes the connection it replaces.
    pub async fn with_database(&self, database: &str) -> Result<Self> {
        let mut config = self.config.clone();
        config.database = database.to_string();
        // The tunnel is shared while it lives; one the jump host has dropped
        // is opened afresh, which is what lets Reconnect recover from it.
        let tunnel = match &self.tunnel {
            Some(tunnel) if !tunnel.is_closed() => Some(tunnel.clone()),
            Some(_) => Self::tunnel(&config, self.ssh_secret.as_deref()).await?,
            None => None,
        };
        let credentials = Credentials {
            password: self.password.clone(),
            ssh: self.ssh_secret.clone(),
        };
        Self::open_through(config, credentials, tunnel, self.remote.clone()).await
    }

    /// Whether this is a SQLite file on an SSH host, edited as a local copy
    /// that [`upload`](Self::upload) sends back.
    pub fn is_remote_file(&self) -> bool {
        self.remote.is_some()
    }

    /// Whether the local copy of a remote file holds writes the server does
    /// not have yet. Always `false` for any other connection.
    pub fn has_unuploaded_changes(&self) -> bool {
        self.remote
            .as_ref()
            .is_some_and(|remote| remote.has_changes())
    }

    /// Where the local copy of a remote file is kept: left there, not
    /// deleted, when the connection closes with changes not uploaded.
    pub fn remote_copy_dir(&self) -> Option<&std::path::Path> {
        self.remote.as_ref().map(|remote| remote.dir())
    }

    /// The file SQLite has open: the local copy of a remote file, or the
    /// saved path.
    pub(crate) fn sqlite_file(&self) -> std::path::PathBuf {
        match &self.remote {
            Some(remote) => remote.local_path().to_path_buf(),
            None => self.config.database.clone().into(),
        }
    }

    /// Send the local copy of a remote SQLite file back to its SSH host.
    ///
    /// What goes is a snapshot (`VACUUM INTO`) rather than the file itself,
    /// so it is whole even while a tab holds a transaction open — whose
    /// uncommitted writes stay behind. Unless `force` is set, a server file
    /// that changed since it was downloaded is left alone and reported as
    /// [`Upload::ServerChanged`] for the user to decide about.
    pub async fn upload(&self, force: bool) -> Result<Upload> {
        let Some(remote) = &self.remote else {
            anyhow::bail!("this connection's file is not on an SSH host");
        };
        self.refuse_read_only("the file was not uploaded")?;
        let Pool::Sqlite(pool) = &self.pool else {
            anyhow::bail!("only a SQLite file can be uploaded");
        };
        let mark = remote.mark();
        let snapshot = remote.snapshot_path();
        let result = async {
            sqlite::snapshot(pool, &snapshot)
                .await
                .map_err(health::plain)?;
            remote.upload(&snapshot, mark, force).await
        }
        .await;
        let _ = tokio::fs::remove_file(&snapshot).await;
        result
    }

    /// Databases the user can switch to on this server.
    pub async fn databases(&self) -> Result<Vec<String>> {
        let sql = match self.config.engine {
            Engine::Postgres => postgres::DATABASES_SQL,
            Engine::MySql => mysql::DATABASES_SQL,
            Engine::Sqlite => sqlite::DATABASES_SQL,
        };

        let result = self.run_query(sql).await?;
        Ok(result
            .rows
            .iter()
            .filter_map(|row| row.first().cloned().flatten())
            .collect())
    }

    /// Tables and views in the current database.
    pub async fn objects(&self) -> Result<Vec<DatabaseObject>> {
        let sql = match self.config.engine {
            Engine::Postgres => postgres::OBJECTS_SQL,
            Engine::MySql => mysql::OBJECTS_SQL,
            Engine::Sqlite => sqlite::OBJECTS_SQL,
        };

        let result = self.run_query(sql).await?;
        Ok(result
            .rows
            .iter()
            .filter_map(|row| self.object_row(row))
            .collect())
    }

    /// Every table in the current database with its columns, for the ER
    /// diagram: the tables [`Self::objects`] lists (views left out), each
    /// with its columns in ordinal order and which of them form the primary
    /// key. One bulk read for the columns rather than one per table.
    pub async fn erd_tables(&self) -> Result<Vec<ErdTable>> {
        let sql = match self.config.engine {
            Engine::Postgres => postgres::ERD_COLUMNS_SQL,
            Engine::MySql => mysql::ERD_COLUMNS_SQL,
            Engine::Sqlite => sqlite::ERD_COLUMNS_SQL,
        };
        let objects = self.objects().await?;
        let result = self.run_query(sql).await?;

        let mut columns: HashMap<(Option<String>, String), Vec<ErdColumn>> = HashMap::new();
        for row in &result.rows {
            let text = |index: usize| {
                row.get(index)
                    .and_then(|cell| cell.clone())
                    .unwrap_or_default()
            };
            let schema = self.shown_schema(row.first().cloned().flatten());
            columns
                .entry((schema, text(1)))
                .or_default()
                .push(ErdColumn {
                    name: text(2),
                    data_type: text(3),
                    primary_key: text(4) == "PRI",
                });
        }

        Ok(objects
            .into_iter()
            .filter(|object| object.kind == ObjectKind::Table)
            .map(|object| {
                let columns = columns
                    .remove(&(object.schema.clone(), object.name.clone()))
                    .unwrap_or_default();
                ErdTable {
                    schema: object.schema,
                    name: object.name,
                    columns,
                }
            })
            .collect())
    }

    /// Every foreign key in the current database, for the ER diagram: the
    /// referencing and referenced tables plus the constraint name. The two
    /// server engines answer in one query each; SQLite reports foreign keys
    /// per table, so this loops its tables — still fast, all local.
    pub async fn all_foreign_keys(&self) -> Result<Vec<ErdRelation>> {
        match self.config.engine {
            Engine::Postgres => {
                let result = self.run_query(postgres::ALL_FOREIGN_KEYS_SQL).await?;
                Ok(erd::parse_bulk_relations(&result)
                    .into_iter()
                    .map(|mut relation| {
                        // The same rule `objects` applies, so a table in
                        // `public` matches the schema-less table the diagram
                        // was handed rather than missing every edge.
                        relation.from.schema = self.shown_schema(relation.from.schema.take());
                        relation.to.schema = self.shown_schema(relation.to.schema.take());
                        relation
                    })
                    .collect())
            }
            Engine::MySql => {
                let result = self.run_query(mysql::ALL_FOREIGN_KEYS_SQL).await?;
                let database = self.database().to_string();
                Ok(erd::parse_bulk_relations(&result)
                    .into_iter()
                    .map(|mut relation| {
                        // Tables are matched schema-less on this engine: a
                        // reference inside this database drops its schema, and
                        // one into another database keeps it so the match
                        // misses — the diagram does not list that table.
                        if relation.to.schema.as_deref().is_none_or(|s| s == database) {
                            relation.to.schema = None;
                        }
                        relation
                    })
                    .collect())
            }
            Engine::Sqlite => {
                let tables = self.run_query(sqlite::TABLE_NAMES_SQL).await?;
                let mut relations = Vec::new();
                for row in &tables.rows {
                    let Some(name) = row.first().cloned().flatten() else {
                        continue;
                    };
                    let result = self.run_query(&sqlite::foreign_keys_sql(&name)).await?;
                    relations.extend(erd::parse_sqlite_relations(&name, &result));
                }
                Ok(relations)
            }
        }
    }

    /// One row of an object listing: `(schema, name, kind)`, the layout every
    /// engine's `OBJECTS_SQL` shares.
    fn object_row(&self, row: &[Cell]) -> Option<DatabaseObject> {
        let name = row.get(1)?.clone()?;
        let kind = match row.get(2).and_then(|cell| cell.as_deref()) {
            Some(kind) if kind.eq_ignore_ascii_case("VIEW") => ObjectKind::View,
            _ => ObjectKind::Table,
        };

        let schema = self.shown_schema(row.first().cloned().flatten());

        Some(DatabaseObject { schema, name, kind })
    }

    /// Functions, procedures and sequences in the current database.
    pub async fn stored_objects(&self) -> Result<Vec<StoredObject>> {
        let sql = match self.config.engine {
            Engine::Postgres => postgres::ROUTINES_SQL,
            Engine::MySql => mysql::ROUTINES_SQL,
            // SQLite has no stored routines and no sequences.
            Engine::Sqlite => return Ok(Vec::new()),
        };

        let result = self.run_query(sql).await?;
        Ok(result
            .rows
            .iter()
            .filter_map(|row| self.stored_row(row))
            .collect())
    }

    /// One row of a routine listing: `(schema, name, kind, arguments)`, the
    /// layout both engines' `ROUTINES_SQL` share.
    fn stored_row(&self, row: &[Cell]) -> Option<StoredObject> {
        let name = row.get(1)?.clone()?;
        let kind = match row.get(2).and_then(|cell| cell.as_deref())? {
            kind if kind.eq_ignore_ascii_case("PROCEDURE") => StoredKind::Procedure,
            kind if kind.eq_ignore_ascii_case("SEQUENCE") => StoredKind::Sequence,
            _ => StoredKind::Function,
        };
        let schema = self.shown_schema(row.first().cloned().flatten());
        // Both engines give an empty list for a routine of no
        // arguments (Postgres directly, MySQL as a NULL); the
        // parentheses still tell it apart from a sequence.
        let arguments = match kind {
            StoredKind::Sequence => None,
            _ => Some(row.get(3).cloned().flatten().unwrap_or_default()),
        };

        Some(StoredObject {
            schema,
            name,
            arguments,
            kind,
        })
    }

    /// A snapshot of the whole schema, for schema search.
    ///
    /// One bulk read per kind rather than per table, so a session pays for this
    /// once. Tables, views and routines reuse [`Self::objects`] and
    /// [`Self::stored_objects`]; columns, indexes and triggers are the three
    /// new queries. Capped at [`MAX_ENTRIES`], with the untruncated count kept
    /// so the caller can say what was left out.
    pub async fn catalog(&self) -> Result<Catalog> {
        let (columns, indexes, triggers) = match self.config.engine {
            Engine::Postgres => (
                postgres::CATALOG_COLUMNS_SQL,
                postgres::CATALOG_INDEXES_SQL,
                postgres::CATALOG_TRIGGERS_SQL,
            ),
            Engine::MySql => (
                mysql::CATALOG_COLUMNS_SQL,
                mysql::CATALOG_INDEXES_SQL,
                mysql::CATALOG_TRIGGERS_SQL,
            ),
            Engine::Sqlite => (
                sqlite::CATALOG_COLUMNS_SQL,
                sqlite::CATALOG_INDEXES_SQL,
                sqlite::CATALOG_TRIGGERS_SQL,
            ),
        };

        let objects = self.objects().await?;
        let stored = self.stored_objects().await?;
        let columns = self.run_query(columns).await?;
        let indexes = self.run_query(indexes).await?;
        let triggers = self.run_query(triggers).await?;

        // Entries past the cap are counted but never built, so a huge schema
        // costs its rows once rather than twice.
        let total = objects.len()
            + stored.len()
            + columns.rows.len()
            + indexes.rows.len()
            + triggers.rows.len();
        let mut entries: Vec<CatalogEntry> = Vec::with_capacity(total.min(MAX_ENTRIES));
        entries.extend(objects.into_iter().map(CatalogEntry::object));
        entries.extend(stored.into_iter().map(CatalogEntry::routine));
        let members = [
            (&columns.rows, CatalogKind::Column),
            (&indexes.rows, CatalogKind::Index),
            (&triggers.rows, CatalogKind::Trigger),
        ]
        .into_iter()
        .flat_map(|(rows, kind)| rows.iter().map(move |row| (kind, row)));
        for (kind, row) in members {
            if entries.len() >= MAX_ENTRIES {
                break;
            }
            let (owner, name, detail) = self.catalog_row(row);
            entries.push(CatalogEntry::member(kind, owner, name, detail));
        }

        entries.truncate(MAX_ENTRIES);
        Ok(Catalog { entries, total })
    }

    /// A snapshot of `database`'s schema — tables, views, routines, and
    /// columns — for completing `db.table` references without switching the
    /// session there. Lighter than [`Self::catalog`]: indexes and triggers
    /// never complete anything.
    ///
    /// MySQL reads `information_schema` for the named schema on this
    /// connection; SQLite reads the attached database of that name (`main`
    /// just re-reads the current catalog). Postgres refuses: one connection
    /// cannot see another database's catalog, and `db.table` is not valid
    /// Postgres SQL anyway.
    pub async fn catalog_for_database(&self, database: &str) -> Result<Catalog> {
        let (objects, stored, columns) = match self.config.engine {
            Engine::MySql => {
                let param = vec![Some(database.to_string())];
                (
                    self.run_query_with(mysql::OBJECTS_FOR_DB_SQL, param.clone())
                        .await?,
                    self.run_query_with(mysql::ROUTINES_FOR_DB_SQL, param.clone())
                        .await?,
                    self.run_query_with(mysql::COLUMNS_FOR_DB_SQL, param)
                        .await?,
                )
            }
            Engine::Sqlite => {
                if database.eq_ignore_ascii_case("main") {
                    return self.catalog().await;
                }
                // The name is an identifier in one place and a string in the
                // pragma's second argument in the other; both are quoted here
                // rather than bound, the way the other metadata queries are.
                let db = quote_identifier(database, Engine::Sqlite);
                let name = quote_literal(database);
                let objects = self
                    .run_query(&format!(
                        "SELECT NULL AS table_schema, name, \
                         CASE type WHEN 'view' THEN 'VIEW' ELSE 'BASE TABLE' END AS table_type \
                         FROM {db}.sqlite_master \
                         WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
                         ORDER BY name"
                    ))
                    .await?;
                let columns = self
                    .run_query(&format!(
                        "SELECT NULL, m.name, m.type, ti.name, ti.type \
                         FROM {db}.sqlite_master m \
                         JOIN pragma_table_info(m.name, {name}) ti \
                         WHERE m.type IN ('table', 'view') AND m.name NOT LIKE 'sqlite_%' \
                         ORDER BY m.name, ti.cid"
                    ))
                    .await?;
                // SQLite has no stored routines and no sequences.
                (objects, QueryResult::default(), columns)
            }
            Engine::Postgres => {
                anyhow::bail!("cross-database completion is not supported on PostgreSQL")
            }
        };

        let total = objects.rows.len() + stored.rows.len() + columns.rows.len();
        let mut entries: Vec<CatalogEntry> = Vec::with_capacity(total.min(MAX_ENTRIES));
        entries.extend(
            objects
                .rows
                .iter()
                .filter_map(|row| self.object_row(row))
                .map(CatalogEntry::object),
        );
        entries.extend(
            stored
                .rows
                .iter()
                .filter_map(|row| self.stored_row(row))
                .map(CatalogEntry::routine),
        );
        for row in &columns.rows {
            if entries.len() >= MAX_ENTRIES {
                break;
            }
            let (owner, name, detail) = self.catalog_row(row);
            entries.push(CatalogEntry::member(
                CatalogKind::Column,
                owner,
                name,
                detail,
            ));
        }
        entries.truncate(MAX_ENTRIES);
        Ok(Catalog { entries, total })
    }
    /// user cannot already see: MySQL's schema is always the current database,
    /// SQLite has one, and Postgres tables usually sit in `public`.
    ///
    /// Every listing goes through this, so the sidebar, the catalog, and a
    /// restored tab all name one table with the same `DatabaseObject`.
    fn shown_schema(&self, schema: Option<String>) -> Option<String> {
        match self.config.engine {
            Engine::Postgres => schema.filter(|schema| schema != "public"),
            Engine::MySql | Engine::Sqlite => None,
        }
    }

    /// One catalog row: `(schema, owning table, its kind, entry name, detail)`,
    /// the layout every engine's catalog query shares.
    fn catalog_row(&self, row: &[Cell]) -> (DatabaseObject, String, String) {
        let text = |index: usize| {
            row.get(index)
                .and_then(|cell| cell.clone())
                .unwrap_or_default()
        };
        // The same rule as `objects`, so a catalog entry's owner is the same
        // `DatabaseObject` the sidebar hands back and an already-open tab is
        // found again.
        let schema = self.shown_schema(Some(text(0)));
        let kind = match text(2) {
            kind if kind.eq_ignore_ascii_case("VIEW") => ObjectKind::View,
            _ => ObjectKind::Table,
        };
        (
            DatabaseObject {
                schema,
                name: text(1),
                kind,
            },
            text(3),
            text(4),
        )
    }

    pub async fn run_query(&self, sql: &str) -> Result<QueryResult> {
        self.run_query_with(sql, Vec::new()).await
    }

    /// The same, binding `params` in order.
    ///
    /// Used by the generated reads — a filtered table view, for one — so a
    /// value the user typed stays a value rather than becoming SQL.
    pub async fn run_query_with(&self, sql: &str, params: Vec<Cell>) -> Result<QueryResult> {
        self.run_query_tagged(sql, params, QuerySource::Internal)
            .await
    }

    /// [`Self::run_query`] for a statement the Agents panel's model asked for,
    /// logged as such.
    ///
    /// The statement runs inside a read-only session of its own, not on the
    /// pool: the agent's gate only lets a `SELECT` through, but a `SELECT` can
    /// still call a function that writes (`nextval`, a user function that
    /// deletes), and the classifier cannot see into one. A read-only
    /// transaction (Postgres, MySQL) or `PRAGMA query_only` (SQLite) has the
    /// server refuse the write instead.
    ///
    /// At most `max_rows` rows are read. The agent's tools ask for one more
    /// than they show, so a cut result still says there was more; whatever
    /// shape of `SELECT` the model wrote — one `clamp_limit` cannot bound,
    /// such as an `OFFSET` with no `LIMIT` — the client never holds more.
    pub(crate) async fn run_query_as_agent(
        &self,
        sql: &str,
        max_rows: usize,
    ) -> Result<QueryResult> {
        self.refuse_write(sql)?;
        let started = Instant::now();
        let result = self.fetch_read_only(sql, Vec::new(), Some(max_rows)).await;
        let outcome = match &result {
            Ok(result) => query_outcome(result),
            Err(error) => QueryOutcome::Error(crate::db::health::describe(error)),
        };
        self.log(sql, QuerySource::Agent, started.elapsed(), outcome);
        result
    }

    /// [`Self::run_query_with`] for a caller that must only ever read,
    /// whatever the connection's safety mode: a dashboard, which runs its
    /// widgets again on every open and refresh with no one there to confirm
    /// a write each time.
    ///
    /// Anything the classifier does not recognise as a read is refused
    /// before it is sent, and the rest runs in a read-only session of its
    /// own, as an agent read does, so a `SELECT` calling a function that
    /// writes is refused by the server.
    pub async fn run_read_with(&self, sql: &str, params: Vec<Cell>) -> Result<QueryResult> {
        if let Some(word) = statement::first_write(sql, self.config.engine) {
            anyhow::bail!("only reads can run here, so the {word} statement was not run");
        }
        let started = Instant::now();
        let result = self.fetch_read_only(sql, params, None).await;
        let outcome = match &result {
            Ok(result) => query_outcome(result),
            Err(error) => QueryOutcome::Error(crate::db::health::describe(error)),
        };
        self.log(sql, QuerySource::Internal, started.elapsed(), outcome);
        result
    }

    /// Run `sql` on a dedicated connection the server holds read-only for
    /// the length of the statement, reading at most `max_rows` rows when
    /// given. The connection closes afterwards rather than going back to the
    /// pool, so a cancelled read cannot leave its transaction, or SQLite's
    /// `query_only`, on a pooled connection.
    async fn fetch_read_only(
        &self,
        sql: &str,
        params: Vec<Cell>,
        max_rows: Option<usize>,
    ) -> Result<QueryResult> {
        let mut connection = self.dedicated().await?;
        let open = match self.config.engine {
            Engine::Postgres => "BEGIN READ ONLY",
            Engine::MySql => "START TRANSACTION READ ONLY",
            Engine::Sqlite => "PRAGMA query_only = ON",
        };
        connection.execute(open).await?;
        let result = connection.fetch_bounded(sql, params, max_rows).await;
        // A read cut short leaves the rest of its rows on the wire, and a
        // `ROLLBACK` would have to drain them first — the very read the cap
        // is there to stop. Closing the connection ends the transaction
        // just as well.
        let cut = max_rows.is_some_and(|max_rows| {
            result
                .as_ref()
                .is_ok_and(|result| result.rows.len() >= max_rows)
        });
        if self.config.engine != Engine::Sqlite && !cut {
            // Nothing was written, so this only ends the transaction; the
            // connection closes either way.
            connection.execute("ROLLBACK").await.ok();
        }
        result
    }

    async fn run_query_tagged(
        &self,
        sql: &str,
        params: Vec<Cell>,
        source: QuerySource,
    ) -> Result<QueryResult> {
        self.refuse_write(sql)?;
        let started = Instant::now();
        let result = self.fetch(sql, params).await;
        let outcome = match &result {
            Ok(result) => query_outcome(result),
            Err(error) => QueryOutcome::Error(crate::db::health::describe(error)),
        };
        self.log(sql, source, started.elapsed(), outcome);
        result
    }

    /// Add one statement to the query log, for the console.
    pub(crate) fn log(
        &self,
        sql: &str,
        source: QuerySource,
        elapsed: Duration,
        outcome: QueryOutcome,
    ) {
        self.query_log.record(LoggedQuery {
            sql: sql.to_string(),
            source,
            outcome,
            elapsed,
            at: jiff::Timestamp::now(),
        });
    }

    /// Keep a statement the user ran from a query tab in their history, as
    /// they wrote it (see [`super::history`] for what counts). Separate from
    /// [`Self::log`], which every statement goes through for the console.
    pub(crate) fn remember(&self, sql: &str, elapsed: Duration, outcome: &QueryOutcome) {
        super::history::record(super::history::HistoryEntry::new(
            self.config.id,
            &self.config.database,
            sql,
            outcome.clone(),
            elapsed,
        ));
    }

    /// Send `sql` with no client-side classification.
    ///
    /// The caller has already decided the statement is safe — [`Self::explain`]
    /// does that with `statement::explained` — so the read-only pool's own
    /// session remains the guard. Skipping [`Self::refuse_write`] is what lets a
    /// read-only connection run `EXPLAIN ANALYZE`, which the classifier would
    /// otherwise refuse for the `ANALYZE` word alone.
    async fn fetch(&self, sql: &str, params: Vec<Cell>) -> Result<QueryResult> {
        let result = match &self.pool {
            Pool::Postgres(pool) => {
                let scale = self.money_scale;
                fetch_all(
                    pool,
                    sql,
                    params,
                    move |row, index| postgres::cell(row, index, scale),
                    postgres::rows_affected,
                )
                .await
            }
            Pool::MySql(pool) => {
                fetch_all(pool, sql, params, mysql::cell, mysql::rows_affected).await
            }
            Pool::Sqlite(pool) => {
                fetch_all(pool, sql, params, sqlite::cell, sqlite::rows_affected).await
            }
        };
        result.map_err(health::plain)
    }

    /// [`Self::run_query_with`] for a read too large to hold: each row goes
    /// to `sink` as it arrives and is let go, so memory stays bounded however
    /// many rows the statement returns. Returns how many rows were read.
    ///
    /// The read runs on a dedicated connection that closes afterwards rather
    /// than going back to the pool: a read stopped partway — the future
    /// dropped, or `sink` failing — leaves the rest of its rows on the wire,
    /// and a pooled connection would have to drain them before its next use.
    /// The statement is logged as the app's own read, like
    /// [`Self::run_query_with`].
    pub async fn stream_query_with(
        &self,
        sql: &str,
        params: Vec<Cell>,
        sink: &mut dyn RowSink,
    ) -> Result<usize> {
        self.refuse_write(sql)?;
        let started = Instant::now();
        let result = match self.dedicated().await {
            Ok(mut connection) => connection.stream(sql, params, sink).await,
            Err(error) => Err(error),
        };
        let outcome = match &result {
            Ok(rows) => QueryOutcome::Rows(*rows),
            Err(error) => QueryOutcome::Error(crate::db::health::describe(error)),
        };
        self.log(sql, QuerySource::Internal, started.elapsed(), outcome);
        result
    }

    /// The raw bytes behind one binary cell, read fresh for a value preview.
    ///
    /// `fetch`/`cell` turn every `BYTEA`/`BLOB` into a `<N bytes>` summary and
    /// let the bytes go, so a preview asks for the one cell again here rather
    /// than carrying the bytes through the grid's whole result. `sql` is
    /// expected to select exactly the one column of the one row being
    /// previewed; `None` covers both "no such row" and "the value is NULL".
    pub async fn fetch_binary(&self, sql: &str, params: Vec<Cell>) -> Result<Option<Vec<u8>>> {
        self.refuse_write(sql)?;
        let result = match &self.pool {
            Pool::Postgres(pool) => {
                fetch_binary_column(pool, sql, params, postgres::raw_bytes).await
            }
            Pool::MySql(pool) => fetch_binary_column(pool, sql, params, mysql::raw_bytes).await,
            Pool::Sqlite(pool) => fetch_binary_column(pool, sql, params, sqlite::raw_bytes).await,
        };
        result.map_err(health::plain)
    }

    /// Read the plan for one statement.
    ///
    /// `sql` is the statement the caller picked — the selection, or the one the
    /// caret is in, as a run does. A statement that already carries its own
    /// `EXPLAIN` header is run as written rather than wrapped again; otherwise
    /// `analyze` chooses between a plain plan and one the server ran the
    /// statement to produce.
    ///
    /// `ANALYZE` is only allowed for a statement that reads: it runs what it
    /// explains, and a write would then happen. The app gates the button as
    /// well, so this refusal is the backstop behind it.
    ///
    /// SQLite has no `EXPLAIN ANALYZE`, so a request for one there is refused
    /// rather than answered with the plain plan.
    /// The same, binding `params` in order — for a statement whose
    /// `:name`/`$name` variables were substituted to bind parameters.
    pub async fn explain_with(
        &self,
        sql: &str,
        params: Vec<Cell>,
        analyze: bool,
    ) -> Result<Explained> {
        let started = Instant::now();
        let result = self.explain_inner(sql, params, analyze).await;
        let outcome = match &result {
            Ok(_) => QueryOutcome::Ran,
            Err(error) => QueryOutcome::Error(crate::db::health::describe(error)),
        };
        self.log(sql, QuerySource::User, started.elapsed(), outcome);
        result
    }

    async fn explain_inner(
        &self,
        sql: &str,
        params: Vec<Cell>,
        analyze: bool,
    ) -> Result<Explained> {
        let statement = sql.trim().trim_end_matches(';').trim();
        // One statement is what a plan describes; a script has no single plan
        // to draw, and the caller's buffer may be a selection of many.
        if statement.is_empty() || statement::split(statement, self.config.engine).len() != 1 {
            anyhow::bail!("Select one statement to explain.");
        }

        // What is being explained, and whether this request runs it: the
        // caller's flag, or an `ANALYZE` the user already wrote into a header
        // of their own.
        let header = statement::explained(statement, self.config.engine);
        let (inner, runs) = match &header {
            Some((inner, analyzes)) => (inner.clone(), analyze || *analyzes),
            None => (statement.to_string(), analyze),
        };
        if runs && let Some(word) = statement::first_write(&inner, self.config.engine) {
            anyhow::bail!("EXPLAIN ANALYZE would run this statement; it changes data ({word}).");
        }

        let already = header.is_some();
        match self.config.engine {
            Engine::Postgres => {
                let sql = match (already, analyze) {
                    (true, _) => statement.to_string(),
                    (false, true) => {
                        format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {inner}")
                    }
                    (false, false) => format!("EXPLAIN (FORMAT JSON) {inner}"),
                };
                let result = self.fetch(&sql, params.clone()).await?;
                let text = result
                    .rows
                    .first()
                    .and_then(|row| row.first())
                    .and_then(|cell| cell.clone())
                    .unwrap_or_else(|| "(no plan returned)".to_string());
                let mut plan = plan::postgres(&text, analyze).unwrap_or_else(|| Plan::raw(&text));
                plan.elapsed = result.elapsed;
                Ok(Explained::Plan(plan))
            }
            Engine::MySql => {
                // The tree format arrived in 8.0.16 and `EXPLAIN ANALYZE` in
                // 8.0.18; MariaDB has neither. A server that answers with
                // something the parser does not know, or refuses the format,
                // gets the classic table shown in the grid instead — detected
                // by trying, never by reading the version.
                let tree = match (already, analyze) {
                    (true, _) => statement.to_string(),
                    (false, true) => format!("EXPLAIN ANALYZE {inner}"),
                    (false, false) => format!("EXPLAIN FORMAT=TREE {inner}"),
                };
                if let Ok(result) = self.fetch(&tree, params.clone()).await {
                    let text = result
                        .rows
                        .first()
                        .and_then(|row| row.first())
                        .and_then(|cell| cell.clone())
                        .unwrap_or_default();
                    if let Some(mut plan) = plan::mysql(&text, analyze) {
                        plan.elapsed = result.elapsed;
                        return Ok(Explained::Plan(plan));
                    }
                }

                let classic = format!("EXPLAIN {inner}");
                let result = self.fetch(&classic, params).await?;
                Ok(Explained::Rows(result))
            }
            Engine::Sqlite => {
                // SQLite's planner can describe a plan but never reports how
                // long a step really took — there is no `EXPLAIN ANALYZE`.
                // Answering a request for actual times with the plain plan
                // would be claiming timings the server never measured, so it
                // is refused instead. The analyze button is disabled for
                // SQLite; this is the backstop behind it.
                if runs {
                    anyhow::bail!(
                        "SQLite has no EXPLAIN ANALYZE, so actual times are not available. \
                         Use Explain to see the query plan."
                    );
                }
                let sql = if already {
                    statement.to_string()
                } else {
                    format!("EXPLAIN QUERY PLAN {inner}")
                };
                let result = self.fetch(&sql, params.clone()).await?;
                let mut plan = plan::sqlite(&result);
                plan.elapsed = result.elapsed;
                Ok(Explained::Plan(plan))
            }
        }
    }

    /// Check one connection out of the pool for a job that needs its session
    /// state to last — an import, or a script run.
    /// The MySQL pool, for cleanup that has to outlive a cancelled run.
    pub(crate) fn mysql_pool(&self) -> Option<sqlx::MySqlPool> {
        match &self.pool {
            Pool::MySql(pool) => Some(pool.clone()),
            _ => None,
        }
    }

    pub(crate) async fn dedicated(&self) -> Result<Dedicated> {
        let dedicated = match &self.pool {
            Pool::Postgres(pool) => Dedicated::postgres(pool, self.money_scale).await,
            Pool::MySql(pool) => Dedicated::mysql(pool).await,
            Pool::Sqlite(pool) => Dedicated::sqlite(pool).await,
        };
        dedicated.map_err(health::plain)
    }

    /// Run a SQL dump against this connection.
    ///
    /// Everything runs on one dedicated connection, so the session state a dump
    /// sets up survives from one statement to the next, and the selected error
    /// policy decides what a failure does. Progress is reported through
    /// `progress` as the dump is read.
    ///
    /// A read-only connection is refused here rather than by the server, so the
    /// reason can name the safety mode.
    pub async fn import_dump(
        &self,
        request: ImportRequest,
        progress: tokio::sync::mpsc::UnboundedSender<ImportProgress>,
    ) -> Result<ImportSummary> {
        self.refuse_read_only("the dump was not imported")?;

        let dialect = match self.config.engine {
            Engine::Postgres => Dialect::Postgres,
            Engine::MySql => Dialect::MySql,
            Engine::Sqlite => Dialect::Sqlite,
        };

        let session = self.dedicated().await?;
        import::run(session, dialect, &request, progress).await
    }

    /// How the rows of `object` can be addressed by a write.
    ///
    /// Read once when a table is opened: the answer only changes when the
    /// table itself does.
    pub async fn row_key(&self, object: &DatabaseObject) -> Result<RowKey> {
        if object.kind == ObjectKind::View {
            return Ok(RowKey::Unavailable("a view cannot be edited"));
        }

        let engine = self.config.engine;
        let sql = match engine {
            // `objects` drops the schema when it is the default one, so an
            // unqualified Postgres table is in `public`.
            Engine::Postgres => postgres::primary_key_sql(
                object.schema.as_deref().unwrap_or("public"),
                &object.name,
            ),
            Engine::MySql => mysql::primary_key_sql(&object.name),
            Engine::Sqlite => sqlite::primary_key_sql(&object.name),
        };

        let result = self.run_query(&sql).await?;
        let columns: Vec<String> = result
            .rows
            .iter()
            .filter_map(|row| row.first().cloned().flatten())
            .collect();

        if !columns.is_empty() {
            return Ok(RowKey::Columns(columns));
        }

        Ok(match engine {
            Engine::Postgres => RowKey::RowId("ctid"),
            Engine::Sqlite => RowKey::RowId("rowid"),
            // MySQL has no row identifier to fall back on.
            Engine::MySql => RowKey::Unavailable("a table without a primary key cannot be edited"),
        })
    }

    /// Whether the result `sql` returned — its columns read from `sources` —
    /// can be written back, and to which table (see [`super::result_edit`]).
    ///
    /// Asks the catalog on the pool, not the tab's own connection: it is
    /// about tables, which the pool sees the same, and the tab may be busy
    /// with its next run by the time this lands. A failure to ask answers
    /// read-only with the reason, never an error: a result that cannot be
    /// edited is still a result.
    pub async fn edit_target(&self, sql: &str, sources: &[ColumnSource]) -> Editability {
        if self.config.safety.is_read_only() {
            return Editability::ReadOnly("this connection is read-only".into());
        }
        if let Some(reason) = statement::edit_blocker(sql, self.config.engine) {
            return Editability::ReadOnly(reason);
        }
        if sources.is_empty() {
            return Editability::ReadOnly(
                "the driver did not say where its columns came from".into(),
            );
        }

        let sources = match self.resolve_sources(sources).await {
            Ok(sources) => sources,
            Err(error) => {
                return Editability::ReadOnly(format!(
                    "where its columns came from could not be read ({})",
                    health::describe(&error)
                ));
            }
        };

        let mut keys = HashMap::new();
        for table in result_edit::tables(&sources) {
            let key = self.result_table_key(&table).await;
            keys.insert(table, key);
        }
        let references = statement::table_references(sql, self.config.engine);
        result_edit::plan(&sources, &keys, &references)
    }

    /// `sources` with Postgres' catalog numbers turned into names.
    async fn resolve_sources(&self, sources: &[ColumnSource]) -> Result<Vec<ColumnSource>> {
        let oids: Vec<String> = sources
            .iter()
            .filter_map(|source| match source {
                ColumnSource::Relation { oid, .. } => Some(oid.to_string()),
                _ => None,
            })
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if oids.is_empty() {
            return Ok(sources.to_vec());
        }

        let result = self
            .run_query(&postgres::relation_columns_sql(&oids))
            .await?;
        let mut names: HashMap<(u32, i16), (String, String, String)> = HashMap::new();
        for row in &result.rows {
            let field = |index: usize| row.get(index).cloned().flatten().unwrap_or_default();
            let (Ok(oid), Ok(attnum)) = (field(0).parse::<u32>(), field(1).parse::<i16>()) else {
                continue;
            };
            names.insert((oid, attnum), (field(2), field(3), field(4)));
        }
        Ok(sources
            .iter()
            .map(|source| match source {
                ColumnSource::Relation { oid, attnum } => match names.get(&(*oid, *attnum)) {
                    Some((schema, table, column)) => ColumnSource::Table {
                        schema: Some(schema.clone()),
                        table: table.clone(),
                        column: column.clone(),
                    },
                    None => ColumnSource::Unknown,
                },
                other => other.clone(),
            })
            .collect())
    }

    /// The primary key of a table a result column came from.
    async fn result_table_key(&self, table: &result_edit::TableRef) -> result_edit::KeyLookup {
        let (schema, name) = table;
        let shown = match schema {
            Some(schema) => format!("{schema}.{name}"),
            None => name.clone(),
        };
        let sql = match (self.config.engine, schema) {
            (Engine::Postgres, schema) => {
                postgres::primary_key_sql(schema.as_deref().unwrap_or("public"), name)
            }
            (Engine::MySql, schema) => mysql::primary_key_in_sql(schema.as_deref(), name),
            (Engine::Sqlite, None) => sqlite::primary_key_sql(name),
            (Engine::Sqlite, Some(schema)) if schema.eq_ignore_ascii_case("main") => {
                sqlite::primary_key_sql(name)
            }
            // The pool cannot see a database (or `temp` table) the tab
            // attached on its own connection, so its tables are not offered.
            (Engine::Sqlite, Some(_)) => {
                return Err(format!("{shown} is in an attached database"));
            }
        };
        let result = self
            .run_query(&sql)
            .await
            .map_err(|_| format!("the primary key of {shown} could not be read"))?;
        Ok(result
            .rows
            .iter()
            .filter_map(|row| row.first().cloned().flatten())
            .collect())
    }

    /// The server's own estimate of how many rows `object` holds, without
    /// counting them: Postgres' `pg_class.reltuples`, MySQL's
    /// `information_schema.tables.table_rows`. `None` where there is no
    /// estimate to be had — SQLite keeps none, a view has none, and a
    /// Postgres table never analyzed says `-1` — so the caller counts.
    pub async fn estimated_rows(&self, object: &DatabaseObject) -> Result<Option<u64>> {
        let sql = match self.config.engine {
            Engine::Postgres => postgres::estimated_rows_sql(
                object.schema.as_deref().unwrap_or("public"),
                &object.name,
            ),
            Engine::MySql => mysql::estimated_rows_sql(&object.name),
            Engine::Sqlite => return Ok(None),
        };
        let result = self.run_query(&sql).await?;
        Ok(first_count(&result).filter(|rows| *rows > 0))
    }

    /// Run a `count(*)` and read its one number back.
    pub async fn count_rows(&self, sql: &str, params: Vec<Cell>) -> Result<u64> {
        let result = self.run_query_with(sql, params).await?;
        first_count(&result).context("the server did not return a row count")
    }

    /// Refuse anything on a read-only connection, saying what did not happen:
    /// "this connection is read-only, so {consequence}". Every write entry
    /// point goes through this, so the refusals read alike.
    pub(crate) fn refuse_read_only(&self, consequence: &str) -> Result<()> {
        if self.config.safety.is_read_only() {
            anyhow::bail!("this connection is read-only, so {consequence}");
        }
        Ok(())
    }

    /// Refuse a statement a read-only connection must not run.
    ///
    /// The server is told to refuse writes as well when the pool is opened;
    /// this is the half that can name the statement it stopped, and that
    /// stops it before it costs a round trip.
    pub(crate) fn refuse_write(&self, sql: &str) -> Result<()> {
        if !self.config.safety.is_read_only() {
            return Ok(());
        }
        if let Some(word) = statement::first_write(sql, self.config.engine) {
            return self.refuse_read_only(&format!("the {word} statement was not run"));
        }
        Ok(())
    }

    /// Run a write and report how many rows it matched.
    ///
    /// Every parameter is bound as text or `NULL`; see
    /// [`typed_placeholder`](super::typed_placeholder) for why that is enough.
    pub async fn execute(&self, sql: &str, params: Vec<Cell>) -> Result<u64> {
        self.execute_logged_as(sql, params, sql, QuerySource::Internal)
            .await
    }

    /// [`Self::execute`] for a write the Agents panel's model asked for,
    /// logged as such.
    ///
    /// The statement runs on a dedicated connection that closes afterwards,
    /// not on the pool. sqlx resets nothing when a connection goes back to
    /// its pool, and at Full access the model may send a statement whose
    /// whole effect is on its session — `SET` (`search_path`, `ROLE`,
    /// MySQL's `autocommit`), `USE`, a `PRAGMA`, a temporary table that
    /// shadows a real one, `LOCK TABLES` — which would otherwise outlive the
    /// write and reach whatever the app next ran on that pooled connection.
    pub(crate) async fn execute_as_agent(&self, sql: &str) -> Result<u64> {
        self.refuse_read_only("the change was not made")?;
        let started = Instant::now();
        let result = match self.dedicated().await {
            Ok(mut connection) => connection.execute_counted(sql).await,
            Err(error) => Err(error),
        };
        let outcome = match &result {
            Ok(affected) => QueryOutcome::Affected(*affected),
            Err(error) => QueryOutcome::Error(crate::db::health::describe(error)),
        };
        self.log(sql, QuerySource::Agent, started.elapsed(), outcome);
        result
    }

    /// [`Self::execute`], recording `shown` in the query log in place of
    /// `sql` — for a statement that carries a secret, such as a password,
    /// which the console must not show.
    pub(crate) async fn execute_logged_as(
        &self,
        sql: &str,
        params: Vec<Cell>,
        shown: &str,
        source: QuerySource,
    ) -> Result<u64> {
        self.refuse_read_only("the change was not made")?;
        let started = Instant::now();
        let result = match &self.pool {
            Pool::Postgres(pool) => execute_with(pool, sql, params, postgres::rows_affected).await,
            Pool::MySql(pool) => execute_with(pool, sql, params, mysql::rows_affected).await,
            Pool::Sqlite(pool) => execute_with(pool, sql, params, sqlite::rows_affected).await,
        }
        .map_err(health::plain);
        let outcome = match &result {
            Ok(affected) => QueryOutcome::Affected(*affected),
            Err(error) => QueryOutcome::Error(crate::db::health::describe(error)),
        };
        self.log(shown, source, started.elapsed(), outcome);
        result
    }

    /// Run every statement in `statements`, in order — the plain-`ALTER
    /// TABLE` half of a schema edit (`schema_view::Change::Statements`).
    ///
    /// Postgres and SQLite run DDL transactionally, so the whole set runs in
    /// one transaction: a statement that fails leaves nothing applied rather
    /// than a rename half-done and a retype missing. MySQL commits DDL
    /// implicitly — the same limit a script run (`script::transaction_blocker`)
    /// and `import::run`'s rollback policy document — so it still runs one
    /// statement at a time, and a failure there leaves what ran before it.
    pub async fn execute_script(&self, statements: &[String]) -> Result<()> {
        self.refuse_read_only("the change was not made")?;
        match &self.pool {
            // MySQL runs one statement at a time through `execute`, which
            // already logs each one; the transactional engines run as one
            // unit with no per-statement result, so the batch is logged here
            // instead.
            Pool::Postgres(pool) => {
                let started = Instant::now();
                let result = execute_script_transactional(pool, statements)
                    .await
                    .map_err(health::plain);
                self.log_script(statements, started.elapsed(), &result);
                result
            }
            Pool::Sqlite(pool) => {
                let started = Instant::now();
                let result = execute_script_transactional(pool, statements)
                    .await
                    .map_err(health::plain);
                self.log_script(statements, started.elapsed(), &result);
                result
            }
            Pool::MySql(_) => {
                for (position, statement) in statements.iter().enumerate() {
                    self.execute(statement, Vec::new()).await.with_context(|| {
                        format!("statement {} of {}", position + 1, statements.len())
                    })?;
                }
                Ok(())
            }
        }
    }

    /// Log a DDL batch that ran (or failed) as one unit, for engines whose
    /// transaction leaves no per-statement result to log individually.
    fn log_script(&self, statements: &[String], elapsed: Duration, result: &Result<()>) {
        let outcome = match result {
            Ok(()) => QueryOutcome::Ran,
            Err(error) => QueryOutcome::Error(crate::db::health::describe(error)),
        };
        self.log(
            &statements.join("; "),
            QuerySource::Internal,
            elapsed,
            outcome,
        );
    }

    /// Rebuild a SQLite table as one atomic change.
    ///
    /// The caller has already generated the body of the procedure (create the
    /// scratch table, copy the rows, drop the old one, rename, put its
    /// indexes/triggers/views back); this owns the parts that cannot be plain
    /// statements: one dedicated connection, foreign keys off around a
    /// transaction, and a foreign-key check before it commits.
    pub async fn rebuild_table(&self, statements: Vec<String>) -> Result<()> {
        self.refuse_read_only("the table was not rebuilt")?;
        match &self.pool {
            Pool::Sqlite(pool) => sqlite::rebuild(pool, &statements).await,
            // Only SQLite needs the copy-and-swap: the other engines restate
            // the table in place.
            Pool::Postgres(_) | Pool::MySql(_) => {
                anyhow::bail!("a table rebuild is only used on SQLite")
            }
        }
    }

    /// Ping one idle pooled connection, to notice a server that dropped it
    /// before the next query does; see [`super::keepalive`]. With `probe`,
    /// a fresh connection is opened to ping when none is idle: the
    /// connection is already known to be lost, and the question is whether
    /// the server is back.
    pub async fn keepalive(&self, probe: bool) -> super::Keepalive {
        match &self.pool {
            Pool::Postgres(pool) => super::keepalive::pool(pool, probe).await,
            Pool::MySql(pool) => super::keepalive::pool(pool, probe).await,
            // A file has no server to lose.
            Pool::Sqlite(_) => super::Keepalive::Skipped,
        }
    }

    pub async fn close(&self) {
        match &self.pool {
            Pool::Postgres(pool) => pool.close().await,
            Pool::MySql(pool) => pool.close().await,
            Pool::Sqlite(pool) => pool.close().await,
        }
    }
}

/// Run one statement on `connection` and turn its rows into a
/// [`QueryResult`].
///
/// Sibling to [`fetch_all`] for a connection held on its own rather than a
/// pool — a [`Dedicated`] one, reached through `Deref`/`DerefMut` the same way
/// `sqlite::rebuild` reaches its own.
///
/// `messages_sql` is a follow-up statement whose rows are
/// (`level`, `code`, `message`) — MySQL's `SHOW WARNINGS` — run on this
/// same connection straight after the statement, so the messages it reports
/// are this statement's and not another session's. `None` where the engine
/// has no such statement; the pool's [`fetch_all`] never takes one, since
/// a pool cannot promise the follow-up lands on the connection that ran
/// the statement.
///
/// `max_rows` stops reading once that many rows are held, so a result the
/// caller will cut anyway never sits whole in memory. The rest of the
/// statement is left unread on the connection, which is then only fit to be
/// closed: no messages are read and nothing else should run on it.
pub(crate) async fn fetch_on<DB, F>(
    connection: &mut DB::Connection,
    sql: &str,
    params: Vec<Cell>,
    cell: F,
    rows_affected: fn(&DB::QueryResult) -> u64,
    messages_sql: Option<&str>,
    max_rows: Option<usize>,
) -> Result<QueryResult>
where
    DB: Database,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    <DB as Database>::Arguments: IntoArguments<DB>,
    for<'q> Option<String>: Encode<'q, DB>,
    String: Type<DB>,
    i64: Type<DB>,
    for<'r> String: Decode<'r, DB>,
    for<'r> i64: Decode<'r, DB>,
    usize: ColumnIndex<DB::Row>,
    F: Fn(&DB::Row, usize) -> Cell,
{
    let statement = AssertSqlSafe(sql.to_string()).into_sql_str();
    let started = Instant::now();
    let mut query = sqlx::query(statement.clone());
    for param in params {
        query = query.bind(param);
    }

    #[allow(deprecated)]
    let mut results = query.fetch_many(&mut *connection);
    let mut rows = Vec::new();
    let mut affected: Option<u64> = None;
    let mut cut = false;
    while let Some(result) = results.next().await {
        match result? {
            Either::Left(done) => {
                *affected.get_or_insert(0) += rows_affected(&done);
            }
            Either::Right(row) => {
                rows.push(row);
                if max_rows.is_some_and(|max| rows.len() >= max) {
                    cut = true;
                    break;
                }
            }
        }
    }
    drop(results);
    let elapsed = started.elapsed();

    // Before anything else runs on this connection — the describe below
    // included, which a statement with no rows gets — so the messages are
    // the statement that just ran, not whatever comes next. Reading them
    // is best-effort: a failure here never fails a query that already
    // ran, it just leaves it without messages. A cut read leaves the
    // statement's remaining rows on the wire, so it asks for nothing more.
    let messages = match messages_sql {
        Some(sql) if !cut => read_messages(&mut *connection, sql).await,
        _ => Vec::new(),
    };

    let ((columns, column_types), sources) = match rows.first() {
        Some(row) => (
            describe_columns(row.columns()),
            describe_sources(row.columns()),
        ),
        None => Executor::describe(&mut *connection, statement)
            .await
            .map(|described| {
                (
                    describe_columns(described.columns()),
                    describe_sources(described.columns()),
                )
            })
            .unwrap_or_default(),
    };

    let rows = rows
        .iter()
        .map(|row| (0..columns.len()).map(|index| cell(row, index)).collect())
        .collect();

    Ok(QueryResult {
        columns,
        column_types,
        sources,
        rows,
        elapsed,
        affected,
        messages,
        session: 0,
    })
}

/// Read a follow-up statement's rows as [`QueryMessage`]s: `level`, `code`,
/// `message` by position. A row that does not read as that shape is skipped,
/// and a follow-up that fails at all reads as no messages — the caller
/// already has its query's rows, and losing them over a diagnostic would
/// be the wrong trade.
///
/// The follow-up runs as raw SQL, not a prepared statement: MySQL's
/// prepared protocol refuses `SHOW WARNINGS` (error 1295, the class
/// `mysql::unpreparable` names), so a prepared call fails here and every
/// MySQL result reads as having no messages at all.
async fn read_messages<DB>(connection: &mut DB::Connection, sql: &str) -> Vec<QueryMessage>
where
    DB: Database,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    <DB as Database>::Arguments: IntoArguments<DB>,
    String: Type<DB>,
    i64: Type<DB>,
    for<'r> String: Decode<'r, DB>,
    for<'r> i64: Decode<'r, DB>,
    usize: ColumnIndex<DB::Row>,
{
    let Ok(rows) = sqlx::raw_sql(AssertSqlSafe(sql.to_string()))
        .fetch_all(&mut *connection)
        .await
    else {
        return Vec::new();
    };
    let mut messages = Vec::new();
    for row in &rows {
        let Ok(level) = row.try_get::<String, _>(0) else {
            continue;
        };
        let Ok(text) = row.try_get::<String, _>(2) else {
            continue;
        };
        // `SHOW WARNINGS` numbers its codes, but the number's shape
        // depends on the driver: text on some protocols, a signed integer
        // on others — and MySQL's Code column is unsigned, which sqlx's
        // checked `try_get` refuses as both text (a non-text column) and
        // a signed integer (an unsigned flag). The last resort reads the
        // raw text-protocol bytes instead, which is sound because the
        // follow-up above runs as raw SQL; a code that reads as none of
        // these still keeps its text.
        let code = row
            .try_get::<String, _>(1)
            .ok()
            .or_else(|| row.try_get::<i64, _>(1).ok().map(|code| code.to_string()))
            .or_else(|| row.try_get_unchecked::<String, _>(1).ok());
        messages.push(QueryMessage { level, code, text });
    }
    messages
}

/// Run `sql` and turn every value into a display string with `cell`.
///
/// Column names come from the returned rows; when a statement returns none,
/// the server is asked to describe it so the grid can still show its shape.
async fn fetch_all<DB, F>(
    pool: &sqlx::Pool<DB>,
    sql: &str,
    params: Vec<Cell>,
    cell: F,
    rows_affected: fn(&DB::QueryResult) -> u64,
) -> Result<QueryResult>
where
    DB: Database,
    for<'c> &'c sqlx::Pool<DB>: Executor<'c, Database = DB>,
    <DB as Database>::Arguments: IntoArguments<DB>,
    for<'q> Option<String>: Encode<'q, DB>,
    String: Type<DB>,
    F: Fn(&DB::Row, usize) -> Cell,
{
    // The statement comes from the user's editor: running it verbatim is the
    // whole point of a database client, so sqlx's injection guard is waived.
    let statement = AssertSqlSafe(sql.to_string()).into_sql_str();

    let started = Instant::now();
    let mut query = sqlx::query(statement.clone());
    for param in params {
        query = query.bind(param);
    }

    // Rows and counts come back in one stream: a statement can both change
    // rows and return them, as `insert ... returning` does. The deprecation on
    // `fetch_many` is about running several statements in one prepared
    // statement; a script is split into single statements before it gets here.
    #[allow(deprecated)]
    let mut results = query.fetch_many(pool);
    let mut rows = Vec::new();
    let mut affected: Option<u64> = None;
    while let Some(result) = results.next().await {
        match result? {
            Either::Left(done) => {
                *affected.get_or_insert(0) += rows_affected(&done);
            }
            Either::Right(row) => rows.push(row),
        }
    }
    drop(results);
    let elapsed = started.elapsed();

    let ((columns, column_types), sources) = match rows.first() {
        Some(row) => (
            describe_columns(row.columns()),
            describe_sources(row.columns()),
        ),
        None => Executor::describe(pool, statement)
            .await
            .map(|described| {
                (
                    describe_columns(described.columns()),
                    describe_sources(described.columns()),
                )
            })
            .unwrap_or_default(),
    };

    let rows = rows
        .iter()
        .map(|row| (0..columns.len()).map(|index| cell(row, index)).collect())
        .collect();

    Ok(QueryResult {
        columns,
        column_types,
        sources,
        rows,
        elapsed,
        affected,
        // A pool read has no session to ask: see `fetch_on`'s
        // `messages_sql`, which only a held connection can carry.
        messages: Vec::new(),
        session: 0,
    })
}

/// Where [`Connection::stream_query_with`] sends a read, a row at a time.
pub trait RowSink: Send {
    /// The result's column names and driver type names, once, before any
    /// row.
    fn columns(&mut self, columns: &[String], types: &[String]) -> Result<()>;

    /// One row, in column order. An error stops the read.
    fn row(&mut self, row: Vec<Cell>) -> Result<()>;
}

/// [`fetch_on`], handing each row to `sink` as it arrives instead of
/// collecting them. The columns are taken from the first row, or — when the
/// statement returns none — from the server's description of it.
pub(crate) async fn stream_on<DB, F>(
    connection: &mut DB::Connection,
    sql: &str,
    params: Vec<Cell>,
    cell: F,
    sink: &mut dyn RowSink,
) -> Result<usize>
where
    DB: Database,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    <DB as Database>::Arguments: IntoArguments<DB>,
    for<'q> Option<String>: Encode<'q, DB>,
    String: Type<DB>,
    F: Fn(&DB::Row, usize) -> Cell,
{
    // The statement is one the app built from the view's own filters, with
    // every value the user typed bound as a parameter.
    let statement = AssertSqlSafe(sql.to_string()).into_sql_str();
    let mut query = sqlx::query(statement.clone());
    for param in params {
        query = query.bind(param);
    }

    let mut rows = query.fetch(&mut *connection);
    let mut width = None;
    let mut count = 0;
    while let Some(row) = rows.next().await {
        let row = row?;
        let width = match width {
            Some(width) => width,
            None => {
                let (columns, types) = describe_columns(row.columns());
                sink.columns(&columns, &types)?;
                *width.insert(columns.len())
            }
        };
        sink.row((0..width).map(|index| cell(&row, index)).collect())?;
        count += 1;
    }
    drop(rows);

    if width.is_none() {
        let (columns, types) = Executor::describe(&mut *connection, statement)
            .await
            .map(|described| describe_columns(described.columns()))
            .unwrap_or_default();
        sink.columns(&columns, &types)?;
    }
    Ok(count)
}

/// Run `sql` and read the first row's first column as raw bytes, bypassing
/// the text `cell` mapping [`fetch_all`] uses for everything else.
async fn fetch_binary_column<DB>(
    pool: &sqlx::Pool<DB>,
    sql: &str,
    params: Vec<Cell>,
    raw_bytes: fn(&DB::Row, usize) -> Option<Vec<u8>>,
) -> Result<Option<Vec<u8>>>
where
    DB: Database,
    for<'c> &'c sqlx::Pool<DB>: Executor<'c, Database = DB>,
    <DB as Database>::Arguments: IntoArguments<DB>,
    for<'q> Option<String>: Encode<'q, DB>,
    String: Type<DB>,
{
    let statement = AssertSqlSafe(sql.to_string()).into_sql_str();
    let mut query = sqlx::query(statement);
    for param in params {
        query = query.bind(param);
    }

    let row = query.fetch_optional(pool).await?;
    Ok(row.and_then(|row| raw_bytes(&row, 0)))
}

/// What a finished read did, for the query log — the same "rows, or rows
/// affected" distinction [`QueryResult::summary`] draws for the status bar.
pub(crate) fn query_outcome(result: &QueryResult) -> QueryOutcome {
    if result.rows.is_empty() && result.affected.is_some() {
        QueryOutcome::Affected(result.affected.unwrap_or_default())
    } else {
        QueryOutcome::Rows(result.row_count())
    }
}

/// Where each of a driver's columns came from.
///
/// Every engine but Postgres answers through sqlx's own [`Column::origin`].
/// Postgres reports a column's table by oid and attribute number, which
/// sqlx turns into a name only for `describe`; those numbers are kept
/// instead, and resolved when someone asks to edit the result.
fn describe_sources<C: Column>(columns: &[C]) -> Vec<ColumnSource> {
    columns
        .iter()
        .map(|column| {
            if let Some(column) = (column as &dyn std::any::Any).downcast_ref::<PgColumn>() {
                return match (column.relation_id(), column.relation_attribute_no()) {
                    (Some(oid), Some(attnum)) if oid.0 != 0 && attnum > 0 => {
                        ColumnSource::Relation { oid: oid.0, attnum }
                    }
                    _ => ColumnSource::Expression,
                };
            }
            match column.origin() {
                sqlx::ColumnOrigin::Table(origin) => {
                    let (schema, table) = match origin.table.split_once('.') {
                        Some((schema, table)) => (Some(schema.to_string()), table.to_string()),
                        None => (None, origin.table.to_string()),
                    };
                    ColumnSource::Table {
                        schema,
                        table,
                        column: origin.name.to_string(),
                    }
                }
                sqlx::ColumnOrigin::Expression => ColumnSource::Expression,
                sqlx::ColumnOrigin::Unknown => ColumnSource::Unknown,
            }
        })
        .collect()
}

/// Split a driver's columns into their names and their type names.
fn describe_columns<C: Column>(columns: &[C]) -> (Vec<String>, Vec<String>) {
    columns
        .iter()
        .map(|column| {
            (
                column.name().to_string(),
                column.type_info().name().to_string(),
            )
        })
        .unzip()
}

/// Run a write, binding `params` in order, and report the rows it matched.
///
/// The count is the driver's own, which is matched rows rather than changed
/// rows on all three engines: sqlx asks MySQL for `FOUND_ROWS` when it
/// connects, so re-saving a row its own value still counts as one.
async fn execute_with<DB>(
    pool: &sqlx::Pool<DB>,
    sql: &str,
    params: Vec<Cell>,
    rows_affected: fn(&DB::QueryResult) -> u64,
) -> Result<u64>
where
    DB: Database,
    for<'c> &'c sqlx::Pool<DB>: Executor<'c, Database = DB>,
    <DB as Database>::Arguments: IntoArguments<DB>,
    for<'q> Option<String>: Encode<'q, DB>,
    String: Type<DB>,
{
    // The statement is generated here rather than typed by the user, and the
    // values in it are bound, so nothing in the string came from outside.
    let statement = AssertSqlSafe(sql.to_string()).into_sql_str();

    let mut query = sqlx::query(statement);
    for param in params {
        query = query.bind(param);
    }

    let result = query.execute(pool).await?;
    Ok(rows_affected(&result))
}

/// Run `statements` inside one transaction, rolling it back rather than
/// committing anything if one of them fails.
///
/// A schema edit's caller only needs to know whether the whole thing went
/// through, so each statement's own row count is discarded.
async fn execute_script_transactional<DB>(
    pool: &sqlx::Pool<DB>,
    statements: &[String],
) -> Result<()>
where
    DB: Database,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    <DB as Database>::Arguments: IntoArguments<DB>,
{
    let mut tx = pool
        .begin()
        .await
        .context("could not start the change's transaction")?;

    for (position, statement) in statements.iter().enumerate() {
        let sql = AssertSqlSafe(statement.clone()).into_sql_str();
        if let Err(error) = sqlx::query(sql).execute(&mut *tx).await {
            tx.rollback().await.ok();
            return Err(anyhow::Error::from(error))
                .with_context(|| format!("statement {} of {}", position + 1, statements.len()));
        }
    }

    tx.commit().await.context("could not commit the change")?;
    Ok(())
}

/// The first cell of a result read as a whole number of rows. A negative or
/// fractional estimate is not a count.
fn first_count(result: &QueryResult) -> Option<u64> {
    result
        .rows
        .first()
        .and_then(|row| row.first())
        .and_then(|cell| cell.as_deref())
        .and_then(|text| text.trim().parse::<u64>().ok())
}
