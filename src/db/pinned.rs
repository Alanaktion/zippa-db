//! The connection a query tab runs on, held for as long as the tab is open.
//!
//! A pool hands each statement whichever connection is free, so a `BEGIN` run
//! in one go and the `UPDATE` run in the next can land on two different server
//! sessions — and the transaction the first one opened goes back into the pool
//! for a table view's edit to fall into. A query tab therefore checks one
//! connection out the first time it runs something and keeps it, the way
//! `psql` keeps one session: transactions, `SET`, `USE`, temporary tables and
//! `LOCK TABLES` all last from one run to the next. The pool is left for the
//! app's own reads and writes — the sidebar, table views, the structure tab.
//!
//! A pinned connection is never handed back to the pool: it is closed when the
//! tab lets it go, so whatever the tab left open is rolled back by the server
//! rather than inherited by someone else. A run that is cancelled part-way
//! closes it as well, since nothing can say what state a statement dropped in
//! the middle left behind; the next run checks out a fresh one.
//!
//! [`TxnState`] is whether the tab has a transaction open, read back after
//! every run so the tab can say so and the app can ask before throwing one
//! away. Postgres and SQLite are asked (see
//! [`Dedicated::transaction_status`]); MySQL offers nothing to ask that sqlx
//! exposes, so its state is followed from the statements themselves — its own
//! transaction control, the statements that commit implicitly, and
//! `autocommit`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Result, anyhow};
use tokio::sync::{OwnedMutexGuard, OwnedSemaphorePermit};

use super::config::Engine;
use super::connection::{Connection, query_outcome};
use super::dedicated::Dedicated;
use super::health::ConnectionTrouble;
use super::query::{Cell, QueryResult};
use super::query_log::{QueryOutcome, QuerySource};
use super::{runtime, script, statement};

/// Whether a pinned connection is inside a transaction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TxnState {
    /// Every statement commits as it runs.
    #[default]
    Idle,
    /// A transaction is open: nothing since it began is visible elsewhere,
    /// and closing the tab would roll it back.
    Open,
    /// Postgres only: a statement failed inside the transaction, and the
    /// server ignores everything but `ROLLBACK` until it ends.
    Failed,
}

impl TxnState {
    /// Whether there is a transaction to commit or roll back.
    pub fn is_open(self) -> bool {
        self != TxnState::Idle
    }
}

/// What a keepalive ping on a query tab's connection found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedKeepalive {
    /// The tab holds no connection, or is using it; nothing was sent.
    Skipped,
    Alive,
    /// The server had dropped the connection; it has been let go, and the
    /// tab's next run opens a fresh one. `transaction` is what the tab had
    /// open on it, rolled back by the server.
    Lost {
        transaction: TxnState,
    },
}

/// The connection a query tab runs on; see the module docs.
///
/// Cheap to clone: every clone is the same connection. Nothing is checked out
/// until the first run.
#[derive(Clone)]
pub struct PinnedConnection {
    connection: Arc<Connection>,
    shared: Arc<Shared>,
}

struct Shared {
    held: Arc<tokio::sync::Mutex<Held>>,
    /// Kept outside `held`, so the UI can read it while a run holds the lock.
    tracker: Mutex<Tracker>,
    /// The server's id for the session, for a cancel sent from elsewhere.
    backend: Mutex<Option<u64>>,
    /// Set while a keepalive ping holds `held`, so a run that finds the lock
    /// taken waits for the ping rather than failing as if the tab were busy.
    pinging: AtomicBool,
    /// Set when a keepalive ping let go of a connection that had a
    /// transaction open. The tab's next run is refused once, whenever it
    /// comes (waiting out that ping, or long after): run on a fresh session
    /// it would commit outside the transaction the user believes is open,
    /// such as staged result edits applied with no savepoint around them.
    lost_transaction: AtomicBool,
    /// Counts the sessions this tab has checked out, so a result can say
    /// which one it was read on and its edits are never written on another.
    sessions: AtomicU64,
}

/// The checked-out connection, and the pool slot it takes up.
#[derive(Default)]
pub(crate) struct Held {
    session: Option<(Dedicated, OwnedSemaphorePermit)>,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            let_go(session);
        }
    }
}

/// What is known about the session's transaction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Tracker {
    state: TxnState,
    /// MySQL only: `autocommit` was turned off, so every statement opens a
    /// transaction if one is not already open.
    manual: bool,
}

impl PinnedConnection {
    pub fn new(connection: Arc<Connection>) -> Self {
        Self {
            connection,
            shared: Arc::new(Shared {
                held: Arc::new(tokio::sync::Mutex::new(Held::default())),
                tracker: Mutex::new(Tracker::default()),
                backend: Mutex::new(None),
                pinging: AtomicBool::new(false),
                lost_transaction: AtomicBool::new(false),
                sessions: AtomicU64::new(0),
            }),
        }
    }

    /// The connection this one was checked out of.
    pub fn connection(&self) -> &Arc<Connection> {
        &self.connection
    }

    /// Whether `other` is a clone of this same pinned connection — the same
    /// server session — rather than a pin another tab holds.
    pub fn is_clone_of(&self, other: &PinnedConnection) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    /// Whether the tab has a transaction open, as of the last run.
    /// Which of the tab's sessions it holds, or last held. Each result
    /// carries the one that read it ([`QueryResult::session`]), which is
    /// what [`Self::write_rows`] is handed back.
    #[cfg(test)]
    pub fn session_number(&self) -> u64 {
        self.shared.sessions.load(Ordering::Acquire)
    }

    pub fn state(&self) -> TxnState {
        self.shared
            .tracker
            .lock()
            .map(|tracker| tracker.state)
            .unwrap_or_default()
    }

    /// Whether a run holds the connection right now. A keepalive ping does
    /// not count: a run that meets one waits the moment it takes.
    pub fn is_busy(&self) -> bool {
        self.shared.held.try_lock().is_err() && !self.shared.pinging.load(Ordering::Acquire)
    }

    /// Run one statement the user typed and read back its rows, logged for
    /// the console as theirs.
    ///
    /// A read-only connection refuses a write here exactly as it does on the
    /// pool, before anything is checked out.
    /// Run one statement, substituting the tab's `:name`/`$name` variables first.
    ///
    /// A placeholder in a value position becomes a bind parameter; one where
    /// a bind cannot go is pasted in as written. A variable without a value
    /// refuses the run before anything is sent.
    ///
    /// The tests' way in: a query tab uses [`Self::run_query_recorded`] so
    /// the history keeps the text without the tab's implicit `LIMIT`.
    #[cfg(test)]
    pub async fn run_query_with(
        &self,
        sql: &str,
        variables: &[super::params::Variable],
    ) -> Result<QueryResult> {
        self.run_query_recorded(sql, sql, variables).await
    }

    /// The same, keeping `typed` in the query history rather than `sql`:
    /// a tab sends its implicit `LIMIT` along, but what the user wrote is
    /// what reopening the entry should give back. The console still shows
    /// what was sent.
    pub async fn run_query_recorded(
        &self,
        sql: &str,
        typed: &str,
        variables: &[super::params::Variable],
    ) -> Result<QueryResult> {
        let engine = self.connection.config.engine;
        let started = Instant::now();
        let substituted =
            super::params::substitute(sql, variables, engine).and_then(|(sql, params)| {
                self.connection.refuse_write(&sql)?;
                Ok((sql, params))
            });
        let (sql, params) = match substituted {
            Ok(substituted) => substituted,
            Err(error) => {
                // Refused before anything was sent: nothing for the console,
                // but the attempt is still worth finding again to fix.
                let outcome = QueryOutcome::Error(crate::db::health::describe(&error));
                self.connection.remember(typed, started.elapsed(), &outcome);
                return Err(error);
            }
        };
        let result = self.fetch_with(&sql, params).await;
        let (elapsed, outcome) = match &result {
            Ok(result) => (result.elapsed, query_outcome(result)),
            Err(error) => (
                started.elapsed(),
                QueryOutcome::Error(crate::db::health::describe(error)),
            ),
        };
        self.connection.remember(typed, elapsed, &outcome);
        self.connection
            .log(&sql, QuerySource::User, elapsed, outcome);
        result
    }

    /// Write a query result's staged edits back, one generated statement at
    /// a time, each of which must match exactly one row.
    ///
    /// On the tab's own connection rather than the pool, so the rows it read
    /// inside an open transaction are the rows it writes, inside the same
    /// transaction — and a lock it holds does not leave the write waiting on
    /// itself. The batch is all or nothing: with no transaction open it runs
    /// in one of its own, and inside the tab's it runs under a savepoint, so
    /// a failure part-way leaves nothing written and Apply can be tried
    /// again without repeating a row that already went in. Logged for the
    /// console as the app's own SQL, and kept out of the query history: the
    /// user typed cells, not these statements.
    ///
    /// `read_on` is the [`QueryResult::session`] the rows were read on. Once
    /// that session is gone — a keepalive ping or a failed statement let go
    /// of it — the write is refused every time, not only once: the rows may
    /// have been read inside a transaction that went with it, and written on
    /// a fresh session they would be committed outside it.
    pub async fn write_rows(
        &self,
        statements: Vec<(String, Vec<Cell>)>,
        read_on: u64,
    ) -> Result<()> {
        self.connection
            .refuse_read_only("the edits were not written")?;
        let mut guard = self.lock_on(Some(read_on)).await?;
        let was = guard.state();
        if was == TxnState::Failed {
            return Err(anyhow!(
                "the tab's transaction has failed, so nothing more runs in it until it is \
                 rolled back; the edits were not written"
            ));
        }
        let (open, keep, undo): (&str, &str, &[&str]) = if was.is_open() {
            (
                "SAVEPOINT zippa_result_write",
                "RELEASE SAVEPOINT zippa_result_write",
                &[
                    "ROLLBACK TO SAVEPOINT zippa_result_write",
                    "RELEASE SAVEPOINT zippa_result_write",
                ],
            )
        } else {
            ("BEGIN", "COMMIT", &["ROLLBACK"])
        };

        let mut outcome = self.control(&mut guard, open).await;
        if outcome.is_ok() {
            for (position, (sql, params)) in statements.into_iter().enumerate() {
                let started = Instant::now();
                let result = guard.fetch_with(&sql, params).await;
                guard.note(&sql, result.as_ref().err());
                let logged = match &result {
                    Ok(result) => QueryOutcome::Affected(result.affected.unwrap_or_default()),
                    Err(error) => QueryOutcome::Error(crate::db::health::describe(error)),
                };
                self.connection
                    .log(&sql, QuerySource::Internal, started.elapsed(), logged);
                match result {
                    Ok(result) => {
                        let affected = result.affected.unwrap_or_default();
                        if affected != 1 {
                            outcome = Err(anyhow!(
                                "row {} matched {affected} rows instead of one; \
                                 it may have changed since it was read, so nothing was written",
                                position + 1
                            ));
                            break;
                        }
                    }
                    Err(error) => {
                        outcome = Err(error);
                        break;
                    }
                }
            }
            if outcome.is_ok() {
                outcome = self.control(&mut guard, keep).await;
            }
            if outcome
                .as_ref()
                .is_err_and(|error| ConnectionTrouble::of(error).is_none())
            {
                for sql in undo {
                    if self.control(&mut guard, sql).await.is_err() {
                        // Nothing says what the connection holds now.
                        guard.discard();
                        return outcome;
                    }
                }
            }
        }

        if outcome
            .as_ref()
            .is_err_and(|error| ConnectionTrouble::of(error).is_some())
        {
            guard.discard();
        } else if !guard.settle().await && was.is_open() && outcome.is_ok() {
            // Closing the connection rolled the tab's transaction back,
            // these rows with it.
            return Err(anyhow!(
                "the connection stopped answering after the write, so it was closed and the \
                 tab's transaction rolled back; the edits were not kept"
            ));
        }
        outcome
    }

    /// Run one transaction-control statement of [`Self::write_rows`] and
    /// log it.
    async fn control(&self, guard: &mut PinGuard, sql: &str) -> Result<()> {
        let started = Instant::now();
        let result = guard.execute(sql).await;
        guard.note(sql, result.as_ref().err());
        let logged = match &result {
            Ok(()) => QueryOutcome::Ran,
            Err(error) => QueryOutcome::Error(crate::db::health::describe(error)),
        };
        self.connection
            .log(sql, QuerySource::Internal, started.elapsed(), logged);
        result
    }

    async fn fetch_with(&self, sql: &str, params: Vec<Cell>) -> Result<QueryResult> {
        let mut guard = self.lock().await?;
        let result = guard.fetch_with(sql, params).await;
        guard.note(sql, result.as_ref().err());
        // A connection the server has dropped is let go, so the tab's next run
        // starts on a fresh one. Postgres would find out in `settle`, but
        // MySQL is never asked, and every run after would fail the same way.
        if result
            .as_ref()
            .is_err_and(|error| ConnectionTrouble::of(error).is_some())
        {
            guard.discard();
        } else {
            guard.settle().await;
        }
        result
    }

    /// Take the connection for a run, checking one out of the pool if the tab
    /// does not hold one yet.
    ///
    /// A tab runs one thing at a time — the session refuses a second run
    /// while one is in flight or a script is paused — so finding the lock
    /// taken is an error rather than something to wait for.
    pub(crate) async fn lock(&self) -> Result<PinGuard> {
        self.lock_on(None).await
    }

    /// [`Self::lock`], refusing with `read_on` unless the tab still holds
    /// that session, so nothing read on an earlier one is written on a new
    /// one.
    async fn lock_on(&self, read_on: Option<u64>) -> Result<PinGuard> {
        let mut held = match self.shared.held.clone().try_lock_owned() {
            Ok(held) => held,
            // A keepalive ping is quick, and the run is what the user asked
            // for: wait for the ping instead of refusing the run.
            Err(_) if self.shared.pinging.load(Ordering::Acquire) => {
                self.shared.held.clone().lock_owned().await
            }
            Err(_) => return Err(anyhow!("this tab is still running something")),
        };

        if let Some(read_on) = read_on
            && (held.session.is_none() || self.shared.sessions.load(Ordering::Acquire) != read_on)
        {
            // This answer says what the flag would, so it is not said twice.
            self.shared.lost_transaction.store(false, Ordering::Release);
            return Err(anyhow!(
                "the server closed the connection these rows were read on, rolling back any \
                 transaction it had open, so the edits were not written. Discard them and run \
                 the query again to edit the rows"
            ));
        }

        // Checked with the lock held, so it holds however the run and the
        // ping that set it interleaved.
        if self.shared.lost_transaction.swap(false, Ordering::AcqRel) {
            return Err(anyhow!(
                "the server had closed this tab's connection, rolling back the transaction it \
                 had open, so nothing was run. Run again to start on a fresh connection"
            ));
        }

        if held.session.is_none() {
            let permit = self.connection.pinned_permit()?;
            let mut session = self.connection.dedicated().await?;
            let backend = session.backend_id().await.ok().flatten();
            if let Ok(mut slot) = self.shared.backend.lock() {
                *slot = backend;
            }
            if let Ok(mut tracker) = self.shared.tracker.lock() {
                *tracker = Tracker::default();
            }
            held.session = Some((session, permit));
            self.shared.sessions.fetch_add(1, Ordering::AcqRel);
        }

        Ok(PinGuard {
            held,
            shared: self.shared.clone(),
            engine: self.connection.config.engine,
        })
    }

    /// Ping the server on this tab's connection, to notice one the server
    /// dropped before the tab's next run does; see [`super::keepalive`].
    ///
    /// Skipped when the tab holds no connection (nothing is woken up to be
    /// pinged), when a run or paused script holds it, and on SQLite. A
    /// connection that fails is let go, as a run that finds it dead does,
    /// and the answer says whether it had a transaction open, which went
    /// with it.
    pub async fn keepalive(&self) -> PinnedKeepalive {
        if self.connection.config.engine == Engine::Sqlite {
            return PinnedKeepalive::Skipped;
        }
        // Raised before the lock is tried, so a run that finds it taken by
        // this ping, however soon after, waits for it.
        let _pinging = Pinging::raise(&self.shared.pinging);
        let Ok(held) = self.shared.held.clone().try_lock_owned() else {
            return PinnedKeepalive::Skipped;
        };
        let mut guard = PinGuard {
            held,
            shared: self.shared.clone(),
            engine: self.connection.config.engine,
        };
        let Ok(session) = guard.session() else {
            return PinnedKeepalive::Skipped;
        };
        match session.ping().await {
            Ok(()) => PinnedKeepalive::Alive,
            Err(_) => {
                let transaction = guard.state();
                if transaction.is_open() {
                    self.shared.lost_transaction.store(true, Ordering::Release);
                }
                guard.discard();
                PinnedKeepalive::Lost { transaction }
            }
        }
    }

    /// Ask the server to stop whatever this tab is running, from a pooled
    /// connection — the pinned one is busy running it.
    ///
    /// Best-effort and fire-and-forget: the run is abandoned on this side
    /// regardless, which closes the pinned connection, so this only spares
    /// the server finishing a statement no one is waiting for. SQLite has no
    /// server to tell.
    pub fn cancel(&self) {
        let backend = self.shared.backend.lock().ok().and_then(|slot| *slot);
        let Some(backend) = backend else {
            return;
        };
        let connection = self.connection.clone();
        drop(runtime::spawn(async move {
            connection.cancel_backend(backend).await.ok();
        }));
    }
}

/// [`Shared::pinging`], lowered again however the ping ends.
struct Pinging<'a>(&'a AtomicBool);

impl<'a> Pinging<'a> {
    fn raise(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for Pinging<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The pinned connection, held for one run.
pub(crate) struct PinGuard {
    held: OwnedMutexGuard<Held>,
    shared: Arc<Shared>,
    engine: Engine,
}

impl PinGuard {
    /// The connection itself.
    pub(crate) fn session(&mut self) -> Result<&mut Dedicated> {
        self.held
            .session
            .as_mut()
            .map(|(session, _)| session)
            .ok_or_else(|| anyhow!("the tab's connection was closed"))
    }

    /// Run one statement and read back its rows, binding `params` in order.
    ///
    /// Should the run be dropped before the statement comes back — the user
    /// cancelling it — the connection is closed rather than kept: nothing
    /// says where the statement got to, or what it left open.
    pub(crate) async fn fetch_with(&mut self, sql: &str, params: Vec<Cell>) -> Result<QueryResult> {
        let mut flight = Flight {
            guard: self,
            landed: false,
        };
        let result = flight.guard.session()?.fetch_with(sql, params).await;
        flight.landed = true;
        // Read with the lock held, so it names the session that answered.
        let session = flight.guard.shared.sessions.load(Ordering::Acquire);
        result.map(|result| QueryResult { session, ..result })
    }

    /// Run one statement, discarding what it returns. Dropped part-way, it
    /// closes the connection the way [`Self::fetch`] does.
    pub(crate) async fn execute(&mut self, sql: &str) -> Result<()> {
        let mut flight = Flight {
            guard: self,
            landed: false,
        };
        let result = flight.guard.session()?.execute(sql).await;
        flight.landed = true;
        result
    }

    /// Follow what one statement did to the transaction, where the server
    /// cannot simply be asked afterwards (MySQL).
    pub(crate) fn note(&mut self, sql: &str, error: Option<&anyhow::Error>) {
        if self.engine != Engine::MySql {
            return;
        }
        if let Ok(mut tracker) = self.shared.tracker.lock() {
            *tracker = mysql_after(*tracker, sql, error.and_then(mysql_error_number));
        }
    }

    /// Read the transaction state back from the server, where it can be
    /// asked (Postgres and SQLite).
    ///
    /// A connection that cannot even answer is closed, the same as one a
    /// cancel left behind: the next run starts on a fresh one.
    ///
    /// Answers `false` when it closed the connection — and with it any
    /// transaction the tab had open.
    pub(crate) async fn settle(&mut self) -> bool {
        let status = match self.session() {
            Ok(session) => session.transaction_status().await,
            Err(_) => return true,
        };
        match status {
            Ok(Some(state)) => {
                if let Ok(mut tracker) = self.shared.tracker.lock() {
                    tracker.state = state;
                }
                true
            }
            Ok(None) => true,
            Err(_) => {
                self.discard();
                false
            }
        }
    }

    /// Close the connection, rolling back whatever it had open; the next run
    /// checks out a fresh one.
    pub(crate) fn discard(&mut self) {
        if let Some(session) = self.held.session.take() {
            let_go(session);
        }
        if let Ok(mut tracker) = self.shared.tracker.lock() {
            *tracker = Tracker::default();
        }
        if let Ok(mut backend) = self.shared.backend.lock() {
            *backend = None;
        }
    }

    /// The transaction state as of the last statement.
    pub(crate) fn state(&self) -> TxnState {
        self.shared
            .tracker
            .lock()
            .map(|tracker| tracker.state)
            .unwrap_or_default()
    }
}

/// One statement on its way to the server: if it is dropped before it lands,
/// the connection goes with it.
struct Flight<'a> {
    guard: &'a mut PinGuard,
    landed: bool,
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        if !self.landed {
            self.guard.discard();
        }
    }
}

/// Let a checked-out connection go, on the database runtime: closing one
/// needs a Tokio context, and the last handle on a tab's connection is
/// usually dropped on the UI thread.
fn let_go(session: (Dedicated, OwnedSemaphorePermit)) {
    if tokio::runtime::Handle::try_current().is_ok() {
        drop(session);
    } else {
        drop(runtime::spawn(async move { drop(session) }));
    }
}

/// MySQL's error number, for the one error that ends a transaction on its own.
fn mysql_error_number(error: &anyhow::Error) -> Option<u16> {
    error
        .downcast_ref::<sqlx::Error>()
        .and_then(|error| error.as_database_error())
        .and_then(|error| error.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>())
        .map(|error| error.number())
}

/// MySQL's deadlock error, which rolls the whole transaction back.
const MYSQL_DEADLOCK: u16 = 1213;

/// What one statement left MySQL's transaction state as, worked out from the
/// statement and whether it failed (`error` is MySQL's error number).
///
/// MySQL ends a transaction implicitly before most DDL, `LOCK TABLES`, and
/// the rest of the list `script::transaction_blocker` keeps, whether or not
/// the statement then succeeds. With `autocommit` off every statement opens a
/// transaction if none is open, and a `COMMIT` only ends the current one.
fn mysql_after(tracker: Tracker, sql: &str, error: Option<u16>) -> Tracker {
    let words = statement::leading_words(sql, 6, Engine::MySql);
    let word = |index: usize| words.get(index).map(String::as_str).unwrap_or("");
    let ok = error.is_none();
    let open = Tracker {
        state: TxnState::Open,
        ..tracker
    };
    let idle = Tracker {
        state: TxnState::Idle,
        ..tracker
    };

    if error == Some(MYSQL_DEADLOCK) {
        return idle;
    }

    match word(0) {
        "BEGIN" if !ok => tracker,
        "BEGIN" => open,
        "START" if word(1) == "TRANSACTION" => {
            if ok {
                open
            } else {
                tracker
            }
        }
        "COMMIT" | "ROLLBACK" if words.iter().any(|word| word == "TO") => tracker,
        "COMMIT" | "ROLLBACK" if !ok => tracker,
        // `AND CHAIN` starts the next transaction straight away.
        "COMMIT" | "ROLLBACK" if chains(&words) => open,
        "COMMIT" | "ROLLBACK" => idle,
        "SET" if words.iter().any(|word| word == "AUTOCOMMIT") => {
            if !ok {
                return tracker;
            }
            let at = words
                .iter()
                .position(|word| word == "AUTOCOMMIT")
                .unwrap_or_default();
            let value = match word(at + 1) {
                "=" => word(at + 2),
                value => value,
            };
            match value {
                // Turning it back on commits what was open.
                "1" | "ON" | "TRUE" => Tracker {
                    state: TxnState::Idle,
                    manual: false,
                },
                // `0`, `OFF`, `FALSE`, and anything this cannot read (a quoted
                // `'OFF'`, a variable): taking it as off is the careful guess,
                // since the cost is a question on close that turns out not to
                // be needed, where the other guess loses an open transaction
                // without one.
                _ => Tracker {
                    manual: true,
                    ..tracker
                },
            }
        }
        _ if script::implicitly_commits(Engine::MySql, &words) => {
            // The commit happens before the statement runs; with autocommit
            // off, a statement that then succeeds is in a new transaction —
            // but DDL commits after itself too, so it is left idle.
            idle
        }
        _ if ok && tracker.manual => open,
        _ => tracker,
    }
}

/// Whether a `COMMIT`/`ROLLBACK` carries `AND CHAIN` (and not `AND NO
/// CHAIN`), which opens the next transaction as it ends this one.
fn chains(words: &[String]) -> bool {
    words
        .iter()
        .position(|word| word == "CHAIN")
        .is_some_and(|at| at == 0 || words[at - 1] != "NO")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(steps: &[(&str, Option<u16>)]) -> TxnState {
        steps
            .iter()
            .fold(Tracker::default(), |tracker, (sql, error)| {
                mysql_after(tracker, sql, *error)
            })
            .state
    }

    #[test]
    fn mysql_transaction_control_opens_and_ends_one() {
        assert_eq!(after(&[("begin", None)]), TxnState::Open);
        assert_eq!(
            after(&[("start transaction read only", None)]),
            TxnState::Open
        );
        assert_eq!(after(&[("begin", None), ("commit", None)]), TxnState::Idle);
        assert_eq!(
            after(&[("begin", None), ("rollback", None)]),
            TxnState::Idle
        );
        assert_eq!(
            after(&[
                ("begin", None),
                ("savepoint a", None),
                ("rollback to a", None)
            ]),
            TxnState::Open
        );
        assert_eq!(
            after(&[("begin", None), ("commit and chain", None)]),
            TxnState::Open
        );
        assert_eq!(
            after(&[("begin", None), ("commit and no chain", None)]),
            TxnState::Idle
        );
        assert_eq!(
            after(&[
                ("begin", None),
                ("commit work and no chain no release", None)
            ]),
            TxnState::Idle
        );
        assert_eq!(
            after(&[("begin", None), ("commit work and chain no release", None)]),
            TxnState::Open
        );
        // A `BEGIN` the server refused opened nothing.
        assert_eq!(after(&[("begin", Some(1064))]), TxnState::Idle);
    }

    #[test]
    fn mysql_implicit_commits_end_a_transaction() {
        assert_eq!(
            after(&[("begin", None), ("create table t (a int)", None)]),
            TxnState::Idle
        );
        assert_eq!(
            after(&[("begin", None), ("lock tables t write", None)]),
            TxnState::Idle
        );
        // The commit comes first, so a DDL statement that fails still ends it.
        assert_eq!(
            after(&[("begin", None), ("alter table nope add b int", Some(1146))]),
            TxnState::Idle
        );
        // A temporary table does not commit.
        assert_eq!(
            after(&[("begin", None), ("create temporary table t (a int)", None)]),
            TxnState::Open
        );
    }

    #[test]
    fn mysql_errors_keep_a_transaction_open_except_a_deadlock() {
        assert_eq!(
            after(&[("begin", None), ("insert into nope values (1)", Some(1146))]),
            TxnState::Open
        );
        assert_eq!(
            after(&[
                ("begin", None),
                ("update t set a = 1", Some(MYSQL_DEADLOCK))
            ]),
            TxnState::Idle
        );
    }

    #[test]
    fn mysql_autocommit_off_opens_a_transaction_on_every_statement() {
        assert_eq!(after(&[("set autocommit = 0", None)]), TxnState::Idle);
        assert_eq!(
            after(&[("set @@autocommit = 0", None), ("select 1", None)]),
            TxnState::Open
        );
        assert_eq!(
            after(&[
                ("set autocommit = 0", None),
                ("insert into t values (1)", None)
            ]),
            TxnState::Open
        );
        assert_eq!(
            after(&[
                ("set autocommit = 0", None),
                ("insert into t values (1)", None),
                ("commit", None),
            ]),
            TxnState::Idle
        );
        assert_eq!(
            after(&[
                ("set autocommit = 0", None),
                ("insert into t values (1)", None),
                ("commit", None),
                ("select 1", None),
            ]),
            TxnState::Open
        );
        assert_eq!(
            after(&[
                ("set session autocommit = off", None),
                ("insert into t values (1)", None),
                ("set autocommit = 1", None),
                ("select 1", None),
            ]),
            TxnState::Idle
        );
    }

    #[test]
    fn mysql_autocommit_spelled_as_a_boolean_or_quoted_is_followed() {
        for off in ["set autocommit = false", "set autocommit = 'OFF'"] {
            assert_eq!(
                after(&[(off, None), ("insert into t values (1)", None)]),
                TxnState::Open,
                "{off}"
            );
        }
        assert_eq!(
            after(&[
                ("set autocommit = false", None),
                ("insert into t values (1)", None),
                ("set autocommit = true", None),
            ]),
            TxnState::Idle
        );
    }

    #[test]
    fn plain_statements_leave_mysql_idle() {
        assert_eq!(
            after(&[("select 1", None), ("insert into t values (1)", None)]),
            TxnState::Idle
        );
    }
}
