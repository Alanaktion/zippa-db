//! The process list tab: Postgres and MySQL only, since SQLite has no server
//! to ask. `db::tests` covers `Connection::processes`/`kill_process` (and
//! the ignored live-server tests for the real thing); this file only covers
//! the SQLite gate, which is all a SQLite-backed test session can exercise.

use super::*;
use crate::ui::process_list::ProcessListView;
use crate::ui::session::Tool;

#[gpui_kit::test]
fn a_sqlite_connection_never_opens_a_process_list_tab(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    let before = handle
        .update(cx, |session, _, cx| session.tab_titles(cx))
        .unwrap();

    handle
        .update(cx, |session, window, cx| {
            session.open_tool(Tool::Processes, window, cx)
        })
        .unwrap();

    let after = handle
        .update(cx, |session, _, cx| session.tab_titles(cx))
        .unwrap();
    assert_eq!(
        after, before,
        "SQLite has no server to list processes for, so no tab should open"
    );
    assert!(
        handle
            .update(cx, |session, _, cx| session.active_process_list_view(cx))
            .unwrap()
            .is_none()
    );
}

#[gpui_kit::test]
fn auto_refresh_turns_on_and_off_and_keeps_its_interval(cx: &mut TestAppContext) {
    // SQLite answers the process list with an error, which is enough to
    // drive the timer: only the toggling is under test here.
    let database = runtime::block_on(TempDatabase::new());
    let connection = Arc::new(
        runtime::block_on(Connection::open(database.config(), None))
            .expect("could not open the test database"),
    );
    cx.update(init_ui);

    let view = cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), move |window, cx| {
        ProcessListView::new(connection, window, cx)
    });
    cx.run_until_parked();

    view.update(cx, |view, _, cx| {
        assert!(!view.is_auto_refreshing(), "auto-refresh starts off");
        view.set_auto_refresh(true, cx);
        assert!(view.is_auto_refreshing());
        view.set_auto_refresh_interval(30, cx);
        assert!(
            view.is_auto_refreshing(),
            "a new interval restarts the timer rather than stopping it"
        );
        assert_eq!(view.auto_refresh_interval(), 30);
    })
    .unwrap();

    // Ticks come and go on the timer without disturbing anything.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(95));
    cx.run_until_parked();

    view.update(cx, |view, _, cx| {
        view.set_auto_refresh(false, cx);
        assert!(!view.is_auto_refreshing());
        assert_eq!(view.auto_refresh_interval(), 30, "the interval is kept");
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(60));
    cx.run_until_parked();
}
