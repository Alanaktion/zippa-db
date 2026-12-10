//! Running a CSV import into one table.
//!
//! Like the dump import, the file is read on a blocking thread and handed to
//! the runner a batch at a time through a short channel, and the writes go
//! over one dedicated connection that closes when it is dropped — so a
//! cancelled run leaves no half-open transaction in the pool.
//!
//! Rows go in as multi-row `INSERT`s, each inside a savepoint. When a batch
//! fails, it is rolled back to the savepoint and tried again a row at a
//! time, each row in a savepoint of its own, so a failure is pinned to its
//! line and, under [`OnError::Continue`], only the bad rows are left out.
//! The error policy decides the transactions around that:
//!
//! * [`OnError::Rollback`] — one transaction for the whole run; the first
//!   bad row rolls everything back.
//! * [`OnError::Stop`] — a transaction per batch; the rows before the first
//!   bad one are kept.
//! * [`OnError::Continue`] — a transaction per batch; bad rows are skipped
//!   and listed.
//!
//! A check ([`run`] with `check: Some(rows)`) is a `Continue` run over the
//! head of the file inside one transaction that is always rolled back.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use tokio::sync::mpsc::UnboundedSender;

use super::OnError;
use super::delimited;
use super::infer;
use super::mapping::{OnConflict, TableImport, TargetColumn, cast_type};
use crate::db::config::Engine;
use crate::db::connection::{Connection, DatabaseObject};
use crate::db::dedicated::Dedicated;
use crate::db::query::Cell;
use crate::db::{mysql, postgres, sqlite};

/// How many failed rows are kept, with their fields, for the error list and
/// "Save rejected rows"; the rest are counted.
pub const MAX_ROW_ERRORS: usize = 1000;

/// Said once on a MySQL run that skips duplicates; see `note_written`.
const MYSQL_SKIP_NOTE: &str = "MySQL does not report which rows were already there, so rows skipped as duplicates are counted with the imported ones.";

/// How many batches the reading thread may get ahead of the runner.
const READ_AHEAD: usize = 2;

/// How far along a run is.
#[derive(Debug, Clone, Default)]
pub struct TableProgress {
    /// Compressed bytes read from the file.
    pub bytes: u64,
    /// Size of the file on disk.
    pub total: u64,
    /// Rows read so far, written or not.
    pub rows: u64,
    pub errors: u64,
    pub line: u64,
}

impl TableProgress {
    /// The bar's value, 0..=100.
    pub fn percent(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        (self.bytes as f64 / self.total as f64 * 100.0).clamp(0.0, 100.0) as f32
    }
}

/// One row that was not written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowError {
    pub line: u64,
    pub message: String,
    /// The record as read, so it can be saved, fixed, and imported again.
    pub fields: Vec<String>,
}

/// How a run ended.
#[derive(Debug, Clone, Default)]
pub struct TableSummary {
    /// Rows read from the file.
    pub rows_read: u64,
    /// Rows the server took (inserted or, with Update, updated).
    pub rows_written: u64,
    /// Rows left out because their key was already there (Skip).
    pub rows_skipped: u64,
    pub errors: Vec<RowError>,
    /// Failed rows beyond [`TableSummary::errors`].
    pub dropped_errors: u64,
    pub elapsed: Duration,
    /// The run was undone: a `Rollback` run that hit a bad row.
    pub rolled_back: bool,
    /// A `Stop` run ended at a bad row before the end of the file.
    pub stopped: bool,
    /// A check: nothing was kept, whatever the counts say.
    pub checked: bool,
    /// Things about the run's shape the dialog should say.
    pub notes: Vec<String>,
    /// The engine the run wrote to.
    pub engine: Option<Engine>,
}

impl TableSummary {
    pub fn failures(&self) -> u64 {
        self.errors.len() as u64 + self.dropped_errors
    }

    /// One line for the dialog.
    pub fn summary(&self) -> String {
        let failures = self.failures();
        if self.checked {
            return if failures == 0 {
                format!(
                    "Checked {} — every one would be written",
                    rows(self.rows_read)
                )
            } else {
                format!(
                    "Checked {} — {} would fail",
                    rows(self.rows_read),
                    rows(failures)
                )
            };
        }
        let mut text = if self.rolled_back {
            format!(
                "Rolled back — nothing was imported ({} read)",
                rows(self.rows_read)
            )
        } else {
            format!(
                "Imported {} in {}",
                rows(self.rows_written),
                elapsed(self.elapsed)
            )
        };
        if self.rows_skipped > 0 {
            text.push_str(&format!(
                " · {} already there, skipped",
                rows(self.rows_skipped)
            ));
        }
        if failures > 0 {
            text.push_str(&format!(" · {} failed", rows(failures)));
            if self.dropped_errors > 0 {
                text.push_str(&format!(" (first {} listed)", self.errors.len()));
            }
        }
        if self.stopped {
            text.push_str(" · stopped at the first error");
        }
        text
    }
}

/// `"1 row"` / `"1,204 rows"`.
pub fn rows(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    if count == 1 {
        format!("{grouped} row")
    } else {
        format!("{grouped} rows")
    }
}

fn elapsed(duration: Duration) -> String {
    if duration.as_secs_f64() >= 1.0 {
        format!("{:.1} s", duration.as_secs_f64())
    } else {
        format!("{} ms", duration.as_millis())
    }
}

impl Connection {
    /// The columns of `object` as an import maps them.
    pub async fn import_columns(&self, object: &DatabaseObject) -> Result<Vec<TargetColumn>> {
        let sql = match self.config.engine {
            Engine::Postgres => postgres::import_columns_sql(
                object.schema.as_deref().unwrap_or("public"),
                &object.name,
            ),
            Engine::MySql => mysql::import_columns_sql(&object.name),
            Engine::Sqlite => sqlite::import_columns_sql(&object.name),
        };
        let result = self.run_query(&sql).await?;
        let text =
            |row: &[Cell], index: usize| row.get(index).cloned().flatten().unwrap_or_default();
        let flag = |row: &[Cell], index: usize| text(row, index) == "1";
        Ok(result
            .rows
            .iter()
            .map(|row| {
                let type_name = text(row, 1);
                TargetColumn {
                    name: text(row, 0),
                    kind: infer::kind_of(&type_name),
                    cast_type: cast_type(&text(row, 2)),
                    type_name,
                    nullable: flag(row, 3),
                    has_default: flag(row, 4),
                    generated: flag(row, 5),
                    primary_key: flag(row, 6),
                }
            })
            .collect())
    }

    /// Import a CSV file into a table, or check the first `check` rows of
    /// one without keeping anything.
    ///
    /// A read-only connection is refused here, by name, as the dump import
    /// is: even a check creates and writes inside its transaction.
    pub async fn import_table(
        &self,
        import: TableImport,
        check: Option<usize>,
        progress: UnboundedSender<TableProgress>,
    ) -> Result<TableSummary> {
        self.refuse_read_only("the file was not imported")?;
        let session = self.dedicated().await?;
        run(session, &import, check, progress, self.mysql_pool()).await
    }
}

/// What the reading thread hands the runner.
enum Item {
    Row {
        line: u64,
        fields: Vec<String>,
        cells: Vec<Cell>,
    },
    /// A record that cannot become a row (too few fields).
    Bad {
        line: u64,
        fields: Vec<String>,
        message: String,
    },
}

/// Read, write, and report on `import` over `session`.
pub(crate) async fn run(
    mut session: Dedicated,
    import: &TableImport,
    check: Option<usize>,
    sender: UnboundedSender<TableProgress>,
    cleanup: Option<sqlx::MySqlPool>,
) -> Result<TableSummary> {
    let started = Instant::now();
    let engine = session.engine();
    let opened = delimited::open(&import.path, &import.csv)?;
    let consumed = opened.consumed.clone();
    let total = opened.total_bytes;
    let mut summary = TableSummary {
        checked: check.is_some(),
        engine: Some(engine),
        ..TableSummary::default()
    };
    let mut report = Reporter {
        sender,
        consumed,
        total,
        last: Instant::now(),
    };
    report.emit(&summary, 0);

    let mut policy = if check.is_some() {
        OnError::Continue
    } else {
        import.on_error
    };

    // MyISAM and friends ignore a rollback: a check would really write, and
    // a Rollback run could not undo what it wrote.
    if engine == Engine::MySql && !import.table.create {
        let result = session
            .fetch(&mysql::storage_engine_sql(&import.table.name))
            .await?;
        let storage = result
            .rows
            .first()
            .and_then(|row| row.first().cloned().flatten())
            .unwrap_or_default();
        if !storage.is_empty() && !storage.eq_ignore_ascii_case("InnoDB") {
            if check.is_some() {
                bail!(
                    "the table uses the {storage} storage engine, which cannot roll back, so \
                     it cannot be checked without writing to it"
                );
            }
            if policy == OnError::Rollback && import.empty_first {
                // Without a rollback the delete would be for good, which
                // "Import nothing" promised it would not be.
                bail!(
                    "the table uses the {storage} storage engine, which cannot roll back, so \
                     its rows cannot be deleted first by an import that may be undone — \
                     the table was left as it was"
                );
            }
            if policy == OnError::Rollback {
                policy = OnError::Stop;
                summary.notes.push(format!(
                    "The table uses the {storage} storage engine, which cannot roll back, so \
                     the run stopped at the first error instead."
                ));
            }
        }
    }

    // One transaction for the whole run, or one per batch.
    let whole = check.is_some() || policy == OnError::Rollback;
    // MySQL commits a `CREATE TABLE` on the spot, so a new table is made
    // before the transaction opens — a temporary one for a check, which
    // goes with the connection. An all-or-nothing run drops it again on
    // every way out but success: a rollback, a failure, or (through
    // `orphan`) the run being cancelled.
    let mut orphan = DropOnCancel::default();
    if import.table.create {
        let create = import.create_sql(engine);
        match engine {
            Engine::MySql if check.is_some() => {
                let temporary = create.replacen("CREATE TABLE", "CREATE TEMPORARY TABLE", 1);
                session.execute(&temporary).await?;
            }
            Engine::MySql => {
                session.execute(&create).await?;
                if whole {
                    orphan = DropOnCancel::arm(
                        cleanup,
                        format!("DROP TABLE {}", import.table.qualified(engine)),
                    );
                }
            }
            _ if whole => {}
            _ => session.execute(&create).await?,
        }
    }

    let written = write_file(
        &mut session,
        import,
        check,
        policy,
        whole,
        opened.records,
        &mut summary,
        &mut report,
    )
    .await;
    if let Err(error) = written {
        if whole {
            session.execute("ROLLBACK").await.ok();
        }
        if let Some(drop) = orphan.disarm() {
            session.execute(&drop).await.ok();
        }
        return Err(error);
    }
    if summary.rolled_back
        && let Some(drop) = orphan.disarm()
    {
        session.execute(&drop).await.ok();
    }
    orphan.disarm();
    if check.is_some() && import.table.create && engine == Engine::MySql {
        session
            .execute(&format!(
                "DROP TEMPORARY TABLE {}",
                import.table.qualified(engine)
            ))
            .await
            .ok();
    }

    summary.elapsed = started.elapsed();
    report.emit(&summary, 0);
    Ok(summary)
}

/// Everything after the table exists: the transaction(s), the emptying, and
/// every row of the file. On an error, a `whole` run's transaction is left
/// open for the caller to roll back.
#[allow(
    clippy::too_many_arguments,
    reason = "one run's state, passed down once"
)]
async fn write_file(
    session: &mut Dedicated,
    import: &TableImport,
    check: Option<usize>,
    policy: OnError,
    whole: bool,
    mut records: delimited::Records,
    summary: &mut TableSummary,
    report: &mut Reporter,
) -> Result<()> {
    let engine = session.engine();
    if whole {
        session.execute("BEGIN").await?;
        if import.table.create && engine != Engine::MySql {
            session.execute(&import.create_sql(engine)).await?;
        }
    }
    if import.empty_first {
        if whole {
            session.execute(&import.empty_sql(engine)).await?;
        } else {
            session.execute("BEGIN").await?;
            session.execute(&import.empty_sql(engine)).await?;
            session.execute("COMMIT").await?;
        }
    }

    let batch_size = import.rows_per_batch(engine);
    let (batch_sender, mut batches) = tokio::sync::mpsc::channel::<Result<Vec<Item>>>(READ_AHEAD);
    let reader_import = import.clone();
    // Detached: it ends with the file, or as soon as the runner stops
    // listening — a stop, a failure, or the run being cancelled.
    tokio::task::spawn_blocking(move || {
        let mut skip_header = reader_import.csv.has_header;
        let byte_budget = reader_import.batch_bytes(engine);
        let mut batch = Vec::with_capacity(batch_size);
        let mut batch_bytes = 0usize;
        let mut read = 0usize;
        for record in records.by_ref() {
            let record = match record {
                Ok(record) => record,
                Err(error) => {
                    let _ = batch_sender.blocking_send(Err(error));
                    return;
                }
            };
            if std::mem::take(&mut skip_header) {
                continue;
            }
            // A blank line is not a row.
            if record.fields.len() == 1 && record.fields[0].is_empty() {
                continue;
            }
            if check.is_some_and(|limit| read >= limit) {
                break;
            }
            read += 1;
            batch_bytes += record.fields.iter().map(String::len).sum::<usize>();
            batch.push(match reader_import.row(&record.fields, engine) {
                Ok(cells) => Item::Row {
                    line: record.line,
                    fields: record.fields,
                    cells,
                },
                Err(message) => Item::Bad {
                    line: record.line,
                    fields: record.fields,
                    message,
                },
            });
            let full = batch.len() == batch_size
                || byte_budget.is_some_and(|budget| batch_bytes >= budget);
            if full {
                batch_bytes = 0;
            }
            if full
                && batch_sender
                    .blocking_send(Ok(std::mem::replace(
                        &mut batch,
                        Vec::with_capacity(batch_size),
                    )))
                    .is_err()
            {
                return;
            }
        }
        if !batch.is_empty() {
            let _ = batch_sender.blocking_send(Ok(batch));
        }
    });

    let full_insert = import.insert_sql(engine, batch_size);
    let one_insert = import.insert_sql(engine, 1);
    let mut stop = false;

    while !stop {
        let Some(batch) = batches.recv().await else {
            break;
        };
        let batch = match batch {
            Ok(batch) => batch,
            Err(error) => return Err(error),
        };
        if !whole {
            session.execute("BEGIN").await?;
        }

        // Rows between two bad records go in together.
        let mut pending: Vec<(u64, Vec<String>, Vec<Cell>)> = Vec::new();
        let mut last_line = 0;
        for item in batch {
            match item {
                Item::Row {
                    line,
                    fields,
                    cells,
                } => {
                    summary.rows_read += 1;
                    last_line = line;
                    pending.push((line, fields, cells));
                }
                Item::Bad {
                    line,
                    fields,
                    message,
                } => {
                    stop = flush(
                        session,
                        import,
                        &full_insert,
                        &one_insert,
                        &mut pending,
                        policy,
                        summary,
                    )
                    .await?;
                    if stop {
                        break;
                    }
                    summary.rows_read += 1;
                    last_line = line;
                    record_error(summary, line, fields, message);
                    if policy != OnError::Continue {
                        stop = true;
                        break;
                    }
                }
            }
        }
        if !stop {
            stop = flush(
                session,
                import,
                &full_insert,
                &one_insert,
                &mut pending,
                policy,
                summary,
            )
            .await?;
        }
        report.tick(summary, last_line);

        if !whole {
            // Under Stop, the rows before the bad one are kept.
            session.execute("COMMIT").await?;
        }
    }

    if stop && policy == OnError::Stop {
        summary.stopped = true;
    }
    if whole {
        if check.is_some() || (stop && policy == OnError::Rollback) {
            session.execute("ROLLBACK").await?;
            if check.is_none() {
                summary.rolled_back = true;
                summary.rows_written = 0;
                summary.rows_skipped = 0;
            }
        } else {
            session.execute("COMMIT").await?;
        }
    }
    Ok(())
}

/// Write the rows gathered so far, if there are any. Answers whether the run
/// has to stop.
async fn flush(
    session: &mut Dedicated,
    import: &TableImport,
    full_insert: &str,
    one_insert: &str,
    pending: &mut Vec<(u64, Vec<String>, Vec<Cell>)>,
    policy: OnError,
    summary: &mut TableSummary,
) -> Result<bool> {
    if pending.is_empty() {
        return Ok(false);
    }
    let rows = std::mem::take(pending);
    let engine = session.engine();
    let sql = if rows.len() == import.rows_per_batch(engine) {
        full_insert.to_string()
    } else {
        import.insert_sql(engine, rows.len())
    };
    write_rows(session, import, &sql, one_insert, rows, policy, summary).await
}

/// Write `rows` as one statement, falling back to one row at a time if it
/// fails. Answers whether the run has to stop.
async fn write_rows(
    session: &mut Dedicated,
    import: &TableImport,
    sql: &str,
    one_insert: &str,
    rows: Vec<(u64, Vec<String>, Vec<Cell>)>,
    policy: OnError,
    summary: &mut TableSummary,
) -> Result<bool> {
    let count = rows.len() as u64;
    session.execute("SAVEPOINT zippa_batch").await?;
    let params: Vec<Cell> = rows
        .iter()
        .flat_map(|(_, _, cells)| cells.iter().cloned())
        .collect();
    match session.fetch_with(sql, params).await {
        Ok(result) => {
            session.execute("RELEASE SAVEPOINT zippa_batch").await?;
            note_written(import, summary, count, result.affected);
            return Ok(false);
        }
        Err(_) => {
            session.execute("ROLLBACK TO SAVEPOINT zippa_batch").await?;
            session.execute("RELEASE SAVEPOINT zippa_batch").await?;
        }
    }

    for (line, fields, cells) in rows {
        session.execute("SAVEPOINT zippa_row").await?;
        match session.fetch_with(one_insert, cells).await {
            Ok(result) => {
                session.execute("RELEASE SAVEPOINT zippa_row").await?;
                note_written(import, summary, 1, result.affected);
            }
            Err(error) => {
                session.execute("ROLLBACK TO SAVEPOINT zippa_row").await?;
                session.execute("RELEASE SAVEPOINT zippa_row").await?;
                record_error(summary, line, fields, crate::db::health::describe(&error));
                if policy != OnError::Continue {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn note_written(
    import: &TableImport,
    summary: &mut TableSummary,
    sent: u64,
    affected: Option<u64>,
) {
    match (import.on_conflict, affected) {
        // sqlx connects with `CLIENT_FOUND_ROWS`, so MySQL counts a
        // duplicate that was left alone as a row it matched: the run cannot
        // tell the two apart, and says so once rather than guess.
        (OnConflict::Skip, _) if summary.engine == Some(Engine::MySql) => {
            summary.rows_written += sent;
            if !summary
                .notes
                .iter()
                .any(|note| note.starts_with(MYSQL_SKIP_NOTE))
            {
                summary.notes.push(MYSQL_SKIP_NOTE.to_string());
            }
        }
        (OnConflict::Skip, Some(affected)) => {
            let affected = affected.min(sent);
            summary.rows_written += affected;
            summary.rows_skipped += sent - affected;
        }
        _ => summary.rows_written += sent,
    }
}

fn record_error(summary: &mut TableSummary, line: u64, fields: Vec<String>, message: String) {
    if summary.errors.len() < MAX_ROW_ERRORS {
        summary.errors.push(RowError {
            line,
            message,
            fields,
        });
    } else {
        summary.dropped_errors += 1;
    }
}

/// A MySQL table the run made and must not leave behind if it is
/// cancelled: dropping this while armed drops the table over the pool.
/// The run's own connection closes as the cancelled run is dropped, which
/// rolls back its rows; the `DROP` waits for that on the table's lock.
#[derive(Default)]
struct DropOnCancel(Option<(sqlx::MySqlPool, String)>);

impl DropOnCancel {
    fn arm(pool: Option<sqlx::MySqlPool>, sql: String) -> Self {
        Self(pool.map(|pool| (pool, sql)))
    }

    /// Stand down, answering the `DROP` for the run to send itself.
    fn disarm(&mut self) -> Option<String> {
        self.0.take().map(|(_, sql)| sql)
    }
}

impl Drop for DropOnCancel {
    fn drop(&mut self) {
        if let Some((pool, sql)) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                // The table name was quoted by `qualified`.
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                    .execute(&pool)
                    .await
                    .ok();
            });
        }
    }
}

/// The progress channel, throttled to ten updates a second.
struct Reporter {
    sender: UnboundedSender<TableProgress>,
    consumed: std::sync::Arc<std::sync::atomic::AtomicU64>,
    total: u64,
    last: Instant,
}

impl Reporter {
    fn tick(&mut self, summary: &TableSummary, line: u64) {
        if self.last.elapsed() >= Duration::from_millis(100) {
            self.emit(summary, line);
        }
    }

    fn emit(&mut self, summary: &TableSummary, line: u64) {
        self.last = Instant::now();
        let _ = self.sender.send(TableProgress {
            bytes: self.consumed.load(std::sync::atomic::Ordering::Relaxed),
            total: self.total,
            rows: summary.rows_read,
            errors: summary.failures(),
            line,
        });
    }
}

/// The rejected rows as CSV, with `headers` first, ready to fix and import
/// again.
pub fn rejected_csv(headers: &[String], errors: &[RowError], delimiter: u8) -> Result<String> {
    let mut writer = csv::WriterBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .from_writer(Vec::new());
    if !headers.is_empty() {
        writer.write_record(headers)?;
    }
    for error in errors {
        writer.write_record(&error.fields)?;
    }
    writer.flush()?;
    let bytes = writer
        .into_inner()
        .map_err(|error| anyhow::anyhow!("could not lay out the rejected rows: {error}"))?;
    // Every field was read as UTF-8, so the CSV of them is too.
    Ok(String::from_utf8(bytes)?)
}
