//! A query tab's pinned connection and its transaction.

use super::*;

/// A transaction opened in one run is still open in the next, on a query
/// tab's pinned connection, and only that tab sees what it has not committed.
#[tokio::test]
async fn a_pinned_connection_keeps_a_transaction_between_runs() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let pinned = PinnedConnection::new(connection.clone());
    assert_eq!(pinned.state(), TxnState::Idle, "nothing is checked out yet");

    pinned.run_query_with("BEGIN", &[]).await.expect("begin");
    assert_eq!(pinned.state(), TxnState::Open);
    pinned
        .run_query_with("INSERT INTO items VALUES (3, 'gamma', 3.0, NULL)", &[])
        .await
        .expect("insert");
    assert_eq!(pinned.state(), TxnState::Open);
    let inside = pinned
        .run_query_with("SELECT COUNT(*) FROM items", &[])
        .await
        .expect("count");
    assert_eq!(
        inside.rows[0][0].as_deref(),
        Some("3"),
        "the tab sees its own insert"
    );

    pinned
        .run_query_with("ROLLBACK", &[])
        .await
        .expect("rollback");
    assert_eq!(pinned.state(), TxnState::Idle);
    assert_eq!(
        item_count(&connection).await,
        "2",
        "the insert was rolled back"
    );

    // A checked-out connection holds the pool's close open until it goes.
    drop(pinned);
    connection.close().await;
}

#[tokio::test]
async fn a_pinned_connection_keeps_session_state_between_runs() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let pinned = PinnedConnection::new(connection.clone());

    pinned
        .run_query_with("CREATE TEMP TABLE scratch (a)", &[])
        .await
        .expect("create temp");
    pinned
        .run_query_with("INSERT INTO scratch VALUES (1)", &[])
        .await
        .expect("insert temp");
    pinned
        .run_query_with("PRAGMA foreign_keys = ON", &[])
        .await
        .expect("pragma");

    let rows = pinned
        .run_query_with("SELECT a FROM scratch", &[])
        .await
        .expect("read temp");
    assert_eq!(rows.rows, [[Some("1".to_string())]]);
    let keys = pinned
        .run_query_with("PRAGMA foreign_keys", &[])
        .await
        .expect("read pragma");
    assert_eq!(keys.rows[0][0].as_deref(), Some("1"));

    // The pool's connections never saw the temporary table.
    assert!(connection.run_query("SELECT a FROM scratch").await.is_err());

    // A checked-out connection holds the pool's close open until it goes.
    drop(pinned);
    connection.close().await;
}

#[tokio::test]
async fn a_committed_transaction_is_visible_to_the_pool() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let pinned = PinnedConnection::new(connection.clone());

    pinned.run_query_with("BEGIN", &[]).await.expect("begin");
    pinned
        .run_query_with("DELETE FROM items WHERE id = 2", &[])
        .await
        .expect("delete");
    pinned.run_query_with("COMMIT", &[]).await.expect("commit");
    assert_eq!(pinned.state(), TxnState::Idle);
    assert_eq!(item_count(&connection).await, "1");

    // A checked-out connection holds the pool's close open until it goes.
    drop(pinned);
    connection.close().await;
}

#[tokio::test]
async fn a_read_only_pin_runs_transaction_control_but_refuses_writes() {
    let database = TempDatabase::new().await;
    let connection = Arc::new(
        Connection::open(
            ConnectionConfig {
                safety: SafetyMode::ReadOnly,
                ..database.config()
            },
            None,
        )
        .await
        .expect("could not open the test database"),
    );
    let pinned = PinnedConnection::new(connection.clone());

    pinned
        .run_query_with("BEGIN", &[])
        .await
        .expect("begin is not a write");
    assert_eq!(pinned.state(), TxnState::Open);
    let error = pinned
        .run_query_with("DELETE FROM items", &[])
        .await
        .expect_err("a read-only connection refuses a delete");
    assert!(format!("{error:#}").contains("DELETE"), "{error:#}");
    pinned
        .run_query_with("ROLLBACK", &[])
        .await
        .expect("rollback");
    assert_eq!(pinned.state(), TxnState::Idle);

    // A checked-out connection holds the pool's close open until it goes.
    drop(pinned);
    connection.close().await;
}

/// A script run inside a transaction the tab already has open is a savepoint
/// in it: rolling the script back leaves the tab's own work, and the tab's
/// transaction, as they were.
#[tokio::test]
async fn a_script_inside_an_open_transaction_rolls_back_only_itself() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let pinned = PinnedConnection::new(connection.clone());

    pinned.run_query_with("BEGIN", &[]).await.expect("begin");
    pinned
        .run_query_with("INSERT INTO items VALUES (10, 'mine', 1.0, NULL)", &[])
        .await
        .expect("insert");

    let (run, _) = paused(
        ScriptRun::start(
            pinned.clone(),
            FAILS_IN_THE_MIDDLE,
            &[],
            ScriptMode::Transaction,
            OnFailure::Ask,
        )
        .await,
    );
    let outcome = finished(run.resume(Decision::Abort).await);
    assert!(outcome.rolled_back);
    assert_eq!(
        pinned.state(),
        TxnState::Open,
        "the tab's transaction is still open"
    );

    let count = pinned
        .run_query_with("SELECT COUNT(*) FROM items", &[])
        .await
        .expect("count");
    assert_eq!(
        count.rows[0][0].as_deref(),
        Some("3"),
        "only the tab's insert is left"
    );
    pinned.run_query_with("COMMIT", &[]).await.expect("commit");
    assert_eq!(item_count(&connection).await, "3");

    // A checked-out connection holds the pool's close open until it goes.
    drop(pinned);
    connection.close().await;
}

#[tokio::test]
async fn a_scripts_own_begin_leaves_the_tab_in_a_transaction() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let pinned = PinnedConnection::new(connection.clone());

    finished(
        ScriptRun::start(
            pinned.clone(),
            "BEGIN;\nINSERT INTO items VALUES (3, 'gamma', 3.0, NULL);",
            &[],
            ScriptMode::Autocommit,
            OnFailure::Ask,
        )
        .await,
    );
    assert_eq!(pinned.state(), TxnState::Open);
    pinned
        .run_query_with("ROLLBACK", &[])
        .await
        .expect("rollback");
    assert_eq!(item_count(&connection).await, "2");

    // A checked-out connection holds the pool's close open until it goes.
    drop(pinned);
    connection.close().await;
}

/// A script without a transaction of its own, run while the tab has one
/// open, joins it: a failure is undone alone rather than aborting the tab's
/// transaction, and nothing is kept until the tab commits.
#[tokio::test]
async fn an_autocommit_script_joins_the_tabs_open_transaction() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let pinned = PinnedConnection::new(connection.clone());
    pinned.run_query_with("BEGIN", &[]).await.expect("begin");

    let outcome = finished(
        ScriptRun::start(
            pinned.clone(),
            "INSERT INTO items VALUES (3, 'gamma', 3.0, NULL);\n\
             INSERT INTO items VALUES (1, 'duplicate', 1.0, NULL);\n\
             INSERT INTO items VALUES (4, 'delta', 4.0, NULL);",
            &[],
            ScriptMode::Autocommit,
            OnFailure::Skip,
        )
        .await,
    );
    assert_eq!(outcome.failures.len(), 1, "the duplicate key fails alone");
    assert_eq!(pinned.state(), TxnState::Open);
    pinned
        .run_query_with("ROLLBACK", &[])
        .await
        .expect("rollback");
    assert_eq!(item_count(&connection).await, "2", "nothing was kept");

    // A statement the tab's transaction cannot hold refuses the run before
    // anything is sent.
    pinned.run_query_with("BEGIN", &[]).await.expect("begin");
    let refused = ScriptRun::start(
        pinned.clone(),
        "INSERT INTO items VALUES (3, 'gamma', 3.0, NULL);\nCOMMIT;",
        &[],
        ScriptMode::Autocommit,
        OnFailure::Ask,
    )
    .await;
    let Err(error) = refused else {
        panic!("a COMMIT inside the tab's transaction should be refused");
    };
    assert!(
        format!("{error:#}").contains("commit or roll it back"),
        "{error:#}"
    );
    pinned
        .run_query_with("ROLLBACK", &[])
        .await
        .expect("rollback");
    assert_eq!(item_count(&connection).await, "2");

    drop(pinned);
    connection.close().await;
}

/// Query tabs share a fixed number of connections of their own, so they can
/// never take the ones the sidebar and table views need; one past the cap is
/// told how to free one rather than left waiting.
#[tokio::test]
async fn pinned_connections_are_capped_per_connection() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;

    let mut pins = Vec::new();
    for _ in 0..crate::db::connection::PINNED_MAX {
        let pinned = PinnedConnection::new(connection.clone());
        pinned
            .run_query_with("SELECT 1", &[])
            .await
            .expect("within the cap");
        pins.push(pinned);
    }
    let one_more = PinnedConnection::new(connection.clone());
    let error = one_more
        .run_query_with("SELECT 1", &[])
        .await
        .expect_err("past the cap");
    assert!(
        format!("{error:#}").contains("too many query tabs"),
        "{error:#}"
    );
    // The pool still answers the app's own reads.
    assert_eq!(item_count(&connection).await, "2");

    // Letting one tab go frees its slot.
    drop(pins.pop());
    one_more
        .run_query_with("SELECT 1", &[])
        .await
        .expect("a slot was freed");

    drop((pins, one_more));
    connection.close().await;
}

/// SQLite has no server to lose, so neither the pool nor a tab's connection
/// is pinged.
#[tokio::test]
async fn a_sqlite_connection_has_nothing_to_ping() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    assert_eq!(connection.keepalive(true).await, Keepalive::Skipped);

    let pinned = PinnedConnection::new(connection.clone());
    pinned
        .run_query_with("SELECT 1", &[])
        .await
        .expect("select");
    assert_eq!(pinned.keepalive().await, PinnedKeepalive::Skipped);
}

/// Rows read on a session the tab has since let go of are never written on
/// a fresh one, however often Apply is tried: they may have been read inside
/// a transaction that went with the old session.
#[tokio::test]
async fn a_result_write_is_refused_once_its_session_is_gone() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let pinned = PinnedConnection::new(connection.clone());

    pinned.run_query_with("BEGIN", &[]).await.expect("begin");
    let read = pinned
        .run_query_with("SELECT * FROM items", &[])
        .await
        .expect("select");
    // The result says which session read it, so a tab looking back at it
    // later is not told the number of whatever session it holds by then.
    let read_on = read.session;
    assert_eq!(read_on, pinned.session_number());
    pinned.lock().await.expect("lock").discard();

    let write = || {
        vec![(
            "UPDATE items SET name = 'changed' WHERE id = 1".to_string(),
            Vec::new(),
        )]
    };
    for attempt in 0..2 {
        let refused = pinned
            .write_rows(write(), read_on)
            .await
            .expect_err("the old session's rows should not be written");
        assert!(
            format!("{refused:#}").contains("read on"),
            "attempt {attempt}: {refused:#}"
        );
    }
    // A run in between, which opens a fresh session — here from another
    // tab sharing the connection — does not make them writable either.
    let other_tab = pinned.clone();
    let fresh = other_tab
        .run_query_with("SELECT 1", &[])
        .await
        .expect("a fresh session");
    assert_ne!(fresh.session, read_on, "a new session, a new number");
    // The pool cannot close around a tab's connection.
    drop(other_tab);
    assert!(pinned.write_rows(write(), read_on).await.is_err());
    let name = connection
        .run_query("SELECT name FROM items WHERE id = 1")
        .await
        .expect("read back");
    assert_ne!(name.rows[0][0].as_deref(), Some("changed"));

    // Rows read on the session the tab holds are written as before.
    pinned
        .run_query_with("SELECT * FROM items", &[])
        .await
        .expect("select again");
    pinned
        .write_rows(write(), pinned.session_number())
        .await
        .expect("the write should land");

    drop(pinned);
    connection.close().await;
}

/// A result write is all or nothing: one failing statement leaves nothing
/// of the batch behind, so Apply can be tried again without repeating a row.
#[tokio::test]
async fn a_failed_result_write_leaves_nothing_written() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let pinned = PinnedConnection::new(connection.clone());

    let batch = || {
        vec![
            (
                "INSERT INTO items VALUES (3, 'gamma', 3.0, NULL)".to_string(),
                Vec::new(),
            ),
            // The key is taken.
            (
                "INSERT INTO items VALUES (1, 'again', 1.0, NULL)".to_string(),
                Vec::new(),
            ),
        ]
    };

    // The rows a result write addresses were read on the tab first.
    pinned
        .run_query_with("SELECT * FROM items", &[])
        .await
        .expect("select");
    let read_on = pinned.session_number();
    assert!(pinned.write_rows(batch(), read_on).await.is_err());
    assert_eq!(pinned.state(), TxnState::Idle);
    assert_eq!(
        item_count(&connection).await,
        "2",
        "the first insert is gone too"
    );

    // Inside the tab's own transaction only the batch is undone.
    pinned.run_query_with("BEGIN", &[]).await.expect("begin");
    pinned
        .run_query_with("INSERT INTO items VALUES (4, 'delta', 4.0, NULL)", &[])
        .await
        .expect("insert");
    assert!(pinned.write_rows(batch(), read_on).await.is_err());
    assert_eq!(
        pinned.state(),
        TxnState::Open,
        "the tab's transaction stays"
    );
    let inside = pinned
        .run_query_with("SELECT COUNT(*) FROM items", &[])
        .await
        .expect("count");
    assert_eq!(
        inside.rows[0][0].as_deref(),
        Some("3"),
        "the tab's own insert stays"
    );
    pinned
        .run_query_with("ROLLBACK", &[])
        .await
        .expect("rollback");

    drop(pinned);
    connection.close().await;
}
