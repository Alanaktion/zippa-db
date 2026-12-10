//! Keepalive pings: noticing a dropped connection while nothing is running,
//! rather than with the next query.
//!
//! A ping is the driver's own protocol-level check (Postgres sends an empty
//! sync, MySQL `COM_PING`), not a statement: it is never written to the
//! console or the query history, cannot be refused by a read-only
//! connection, and has nothing for a safety mode to weigh. SQLite has no
//! server, so there is nothing to ping.
//!
//! An ordinary round never opens a connection for its own sake. It borrows
//! one that is already open and idle, so a connection nobody is using (its pool
//! closed its idle connections, or a query tab has not run anything) stays
//! asleep, and a busy one is left to the statement running on it. Only once
//! an open connection has failed its ping, or the connection is already
//! known to be lost, does it go to the server for a fresh one, to tell a
//! server that merely timed out one idle session (MySQL's `wait_timeout`,
//! Postgres's `idle_session_timeout`) from one that is gone.

use std::time::Duration;

use anyhow::Result;

use super::health;

/// How long a ping waits for its answer. The acquire timeout already
/// bounds checking out a fresh connection; this bounds a socket that has
/// gone quiet without being closed.
pub(crate) const PING_TIMEOUT: Duration = health::ACQUIRE_TIMEOUT;

/// The interval a keepalive defaults to, in seconds.
pub const DEFAULT_INTERVAL_SECS: u32 = 60;

/// What one keepalive found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keepalive {
    /// Nothing was open and idle to ping (or there is no server, for
    /// SQLite); nothing was sent.
    Skipped,
    /// An idle connection answered.
    Alive,
    /// An idle connection had been dropped, but the server answered on a
    /// fresh one; the dropped one is closed, and nothing else needs doing.
    Replaced,
    /// The server could not be reached, in the words the UI shows.
    Lost(String),
}

/// Ping an idle connection from `pool`; when `probe`, check out a fresh
/// connection to ping when none is idle (the connection is already known to
/// be lost, and the question is whether it is back).
pub(crate) async fn pool<DB: sqlx::Database>(pool: &sqlx::Pool<DB>, probe: bool) -> Keepalive {
    if pool.is_closed() {
        return Keepalive::Skipped;
    }
    match pool.try_acquire() {
        Some(mut connection) => {
            if ping(&mut *connection).await.is_ok() {
                return Keepalive::Alive;
            }
            // Closed rather than handed back, so no statement is given a
            // connection already known to be dead.
            connection.close_on_drop();
        }
        None if !probe => return Keepalive::Skipped,
        None => {}
    }

    let fresh = async {
        let mut connection = pool.acquire().await?;
        let pinged = ping(&mut *connection).await;
        if pinged.is_err() {
            // Handed back, sqlx would ping it again with no time limit,
            // holding a pool slot on a socket that has stopped answering.
            connection.close_on_drop();
        }
        pinged
    };
    match fresh.await {
        Ok(()) if probe => Keepalive::Alive,
        Ok(()) => Keepalive::Replaced,
        Err(error) => Keepalive::Lost(lost_message(&error)),
    }
}

/// One ping, bounded by [`PING_TIMEOUT`].
pub(crate) async fn ping<C: sqlx::Connection>(connection: &mut C) -> Result<()> {
    match tokio::time::timeout(PING_TIMEOUT, connection.ping()).await {
        Ok(result) => Ok(result?),
        Err(_) => Err(anyhow::Error::new(health::ConnectionTrouble::Lost)),
    }
}

/// What the status says about a server that did not answer. A pool timeout
/// here means a fresh connection could not be opened, not that every
/// connection is busy (a busy pool is never pinged), so it gets words of
/// its own rather than the acquire timeout's.
fn lost_message(error: &anyhow::Error) -> String {
    match health::ConnectionTrouble::of(error) {
        Some(health::ConnectionTrouble::TimedOut) => format!(
            "The server stopped answering: no new connection opened within {} seconds. \
             Reconnect once it is back.",
            health::ACQUIRE_TIMEOUT.as_secs()
        ),
        Some(trouble) => trouble.to_string(),
        None => health::describe(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pool whose server cannot be reached: nothing on port 1 answers.
    fn unreachable() -> sqlx::PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(2))
            .connect_lazy("postgres://nobody@127.0.0.1:1/nothing")
            .expect("the URL should parse")
    }

    #[tokio::test]
    async fn a_pool_with_nothing_open_is_not_woken_to_be_pinged() {
        let pool = unreachable();
        assert_eq!(super::pool(&pool, false).await, Keepalive::Skipped);
        assert_eq!(pool.size(), 0, "no connection should have been opened");
    }

    #[tokio::test]
    async fn a_probe_of_a_server_that_is_gone_reads_as_lost() {
        let pool = unreachable();
        match super::pool(&pool, true).await {
            Keepalive::Lost(message) => assert!(!message.is_empty()),
            other => panic!("expected the server to read as lost, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_closed_pool_is_left_alone() {
        let pool = unreachable();
        pool.close().await;
        assert_eq!(super::pool(&pool, true).await, Keepalive::Skipped);
    }
}
