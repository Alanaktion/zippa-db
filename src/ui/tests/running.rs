//! Running SQL: one statement, a selection, a whole script.

use super::*;
use crate::ui::query_editor::QueryEditor;

#[gpui_kit::test]
fn the_run_shortcut_sends_only_the_statement_the_caret_is_in(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);

    let sql = "insert into items values (3, 'gamma', 3.0, NULL);\n\
               insert into items values (4, 'delta', 4.0, NULL);";
    // The caret sits in the second statement.
    prepare_editor(cx, handle, sql, sql.len());
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(other_count(&database)),
        3,
        "only the statement the caret is in should have run"
    );
    assert_eq!(
        runtime::block_on(name_of(&database, 4)),
        Some("delta".to_string())
    );
}

#[gpui_kit::test]
fn a_selection_is_what_runs(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    let sql = "select * from items;\nselect 1;";
    prepare_editor(cx, handle, sql, 0);
    handle
        .update(cx, |session, _, cx| {
            let editor = session
                .active_editor_for_test(cx)
                .expect("a query tab has an editor");
            editor.update(cx, |editor, cx| {
                // Select the second statement, caret notwithstanding.
                editor.select_for_test(21..30, cx);
                // A selection runs as written, semicolon and all.
                assert_eq!(editor.statement_for_test(cx).as_deref(), Some("select 1;"));
            });
        })
        .unwrap();
}

#[gpui_kit::test]
fn the_script_shortcut_runs_every_statement(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);

    let sql = "insert into items values (3, 'gamma', 3.0, NULL);\n\
               select * from items;\n\
               select name from items where id = 1;";
    prepare_editor(cx, handle, sql, 0);
    press(cx, handle, "secondary-shift-enter");
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(other_count(&database)),
        3,
        "the insert should have run as part of the script"
    );

    let (results, shown) = handle
        .update(cx, |session, _, cx| session.results_for_test(cx))
        .unwrap();
    assert_eq!(results, 3, "one result per statement");
    assert_eq!(shown, 0, "the first one is showing");

    let status = handle
        .update(cx, |session, _, cx| session.active_status_for_test(cx))
        .unwrap();
    assert!(
        status.starts_with("3 statements in") && status.contains("result 1 of 3"),
        "the banner should count the statements: {status}"
    );
}

#[gpui_kit::test]
fn a_result_tab_shows_that_statements_rows(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    prepare_editor(
        cx,
        handle,
        "select * from items;\nselect name from items where id = 1;",
        0,
    );
    press(cx, handle, "secondary-shift-enter");
    cx.run_until_parked();

    handle
        .update(cx, |session, _, cx| session.pick_result_for_test(1, cx))
        .unwrap();
    cx.run_until_parked();

    let (_, shown) = handle
        .update(cx, |session, _, cx| session.results_for_test(cx))
        .unwrap();
    assert_eq!(shown, 1, "the second result should be showing");

    let grid = handle
        .update(cx, |session, _, cx| session.active_grid(cx))
        .unwrap()
        .expect("a query tab has a grid");
    assert_eq!(
        grid.read_with(cx, |grid, cx| grid.column_values_for_test(0, cx)),
        vec![Some("alpha".to_string())],
        "the grid should hold the second statement's rows"
    );
}

#[gpui_kit::test]
fn a_failed_run_shows_its_error_in_the_result_pane(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    prepare_editor(cx, handle, "select * from not_a_table", 0);
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();

    let error = handle
        .update(cx, |session, _, cx| session.active_pane_error_for_test(cx))
        .unwrap()
        .expect("a failed run should leave its error in the result pane");
    assert!(
        error.contains("not_a_table"),
        "the pane should carry the server's message: {error}"
    );

    // A run that works clears the pane's error and shows its rows again.
    prepare_editor(cx, handle, "select * from items", 0);
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();

    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.active_pane_error_for_test(cx))
            .unwrap(),
        None,
        "a successful run should clear the pane's error"
    );
}

#[gpui_kit::test]
fn the_result_pane_copies_a_failed_runs_whole_error(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    prepare_editor(cx, handle, "select * from not_a_table", 0);
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();

    let error = handle
        .update(cx, |session, _, cx| session.active_pane_error_for_test(cx))
        .unwrap()
        .expect("a failed run should leave its error in the result pane");

    click_in_session(cx, handle, "copy-query-error");
    assert_eq!(
        clipboard(cx),
        Some(error.clone()),
        "Copy should take the message as the pane holds it, without the Error: prefix"
    );
    assert!(!error.starts_with("Error"), "{error}");
}

#[gpui_kit::test]
fn a_failed_run_keeps_its_error_in_its_own_tab(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    prepare_editor(cx, handle, "select * from not_a_table", 0);
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();

    // A second tab runs clean and has no error of its own.
    handle
        .update(cx, |session, window, cx| {
            session.open_tab_for_test(window, cx)
        })
        .unwrap();
    prepare_editor(cx, handle, "select * from items", 0);
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();
    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.active_pane_error_for_test(cx))
            .unwrap(),
        None,
        "the second tab should not inherit the first tab's error"
    );

    // Back on the first tab, its error is still in its pane.
    handle
        .update(cx, |session, window, cx| {
            session.activate_tab_for_test(0, window, cx)
        })
        .unwrap();
    let error = handle
        .update(cx, |session, _, cx| session.active_pane_error_for_test(cx))
        .unwrap()
        .expect("the first tab should still hold its error");
    assert!(
        error.contains("not_a_table"),
        "the error should stay with the tab that produced it: {error}"
    );
}

#[gpui_kit::test]
fn a_write_reports_the_rows_it_changed(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    prepare_editor(cx, handle, "update items set score = 9.0", 0);
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();

    let status = handle
        .update(cx, |session, _, cx| session.active_status_for_test(cx))
        .unwrap();
    assert!(
        status.starts_with("2 rows affected in"),
        "a write should say what it changed: {status}"
    );
}

#[gpui_kit::test]
fn cancelling_stops_waiting_on_a_query(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    // Something has to hold the caret for a keystroke to reach the session.
    prepare_editor(cx, handle, "select 1", 0);

    // A query finishes before anything can be cancelled under test, so the
    // running state is set by hand and the cancel path driven from there.
    handle
        .update(cx, |session, _, cx| session.mark_running_for_test(cx))
        .unwrap();
    assert!(
        handle
            .update(cx, |session, _, cx| session.active_is_running(cx))
            .unwrap()
    );

    press(cx, handle, "secondary-.");
    cx.run_until_parked();

    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.active_status_for_test(cx))
            .unwrap(),
        "Cancelled"
    );
    assert!(
        !handle
            .update(cx, |session, _, cx| session.active_is_running(cx))
            .unwrap(),
        "the editor should stop saying it is running"
    );
}

#[gpui_kit::test]
fn the_stop_button_cancels_a_running_query(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    prepare_editor(cx, handle, "select 1", 0);

    // The same hand-set running state the shortcut test drives from: a
    // real query finishes before a click can reach it under test.
    handle
        .update(cx, |session, _, cx| session.mark_running_for_test(cx))
        .unwrap();
    assert!(
        handle
            .update(cx, |session, _, cx| session.active_is_running(cx))
            .unwrap()
    );

    click_in_session(cx, handle, "stop");
    cx.run_until_parked();

    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.active_status_for_test(cx))
            .unwrap(),
        "Cancelled"
    );
    assert!(
        !handle
            .update(cx, |session, _, cx| session.active_is_running(cx))
            .unwrap(),
        "the editor should stop saying it is running"
    );
}

/// Three inserts, the middle one into a table that is not there.
const SCRIPT_FAILING_IN_THE_MIDDLE: &str = "insert into items values (3, 'gamma', 3.0, NULL);\n\
                                            insert into not_a_table values (1);\n\
                                            insert into items values (4, 'delta', 4.0, NULL);";

fn workspace_status(cx: &mut TestAppContext, session: &Entity<Session>) -> String {
    session.read_with(cx, |session, cx| session.active_status_for_test(cx))
}

#[gpui_kit::test]
fn a_failing_script_pauses_and_rolling_back_keeps_nothing(cx: &mut TestAppContext) {
    let (database, handle, session) = workspace_session_with_safety(cx, SafetyMode::Staged);

    prepare_workspace_editor(cx, &handle, &session, SCRIPT_FAILING_IN_THE_MIDDLE);
    press_workspace(cx, &handle, "secondary-shift-enter");

    assert!(
        workspace_dialog_open(cx, &handle),
        "the failure should be asked about"
    );

    click_workspace(cx, &handle, "script-abort");
    cx.run_until_parked();

    assert!(!workspace_dialog_open(cx, &handle));
    assert_eq!(
        runtime::block_on(other_count(&database)),
        2,
        "rolling back should undo the insert before the failure"
    );
    let status = workspace_status(cx, &session);
    assert!(
        status.starts_with("Error: Rolled back"),
        "the status bar should say the script was rolled back: {status}"
    );
}

#[gpui_kit::test]
fn skipping_a_failure_finishes_the_script_and_lists_it(cx: &mut TestAppContext) {
    let (database, handle, session) = workspace_session_with_safety(cx, SafetyMode::Staged);

    prepare_workspace_editor(cx, &handle, &session, SCRIPT_FAILING_IN_THE_MIDDLE);
    press_workspace(cx, &handle, "secondary-shift-enter");
    click_workspace(cx, &handle, "script-skip");
    cx.run_until_parked();

    assert_eq!(runtime::block_on(other_count(&database)), 4);
    let (results, _) = session.read_with(cx, |session, cx| session.results_for_test(cx));
    assert_eq!(results, 3, "two inserts, then the failures");
    let status = workspace_status(cx, &session);
    assert!(
        status.contains("1 statement failed and skipped"),
        "the status bar should count the failures: {status}"
    );
}

#[gpui_kit::test]
fn a_failing_script_of_reads_lists_the_failure_without_asking(cx: &mut TestAppContext) {
    let (_database, handle, session) = workspace_session_with_safety(cx, SafetyMode::Staged);

    prepare_workspace_editor(
        cx,
        &handle,
        &session,
        "select name from items;\nselect * from itemz;\nselect name from items;",
    );
    press_workspace(cx, &handle, "secondary-shift-enter");
    cx.run_until_parked();

    assert!(
        !workspace_dialog_open(cx, &handle),
        "a script that only reads has nothing to roll back, so nothing to ask"
    );
    let (results, _) = session.read_with(cx, |session, cx| session.results_for_test(cx));
    assert_eq!(
        results, 3,
        "both reads' rows, then the failure: the run carries on past it"
    );
    assert_eq!(
        transaction(cx, &session),
        TxnState::Idle,
        "no transaction should be left open for a script of reads"
    );
    let status = workspace_status(cx, &session);
    assert!(
        status.contains("1 statement failed and skipped"),
        "the status bar should count the failure: {status}"
    );
    assert!(
        !session.read_with(cx, |session, cx| session.active_is_running(cx)),
        "the tab should be free to run again"
    );
}

#[gpui_kit::test]
fn the_ignore_errors_shortcut_runs_everything_without_asking(cx: &mut TestAppContext) {
    let (database, handle, session) = workspace_session_with_safety(cx, SafetyMode::Staged);

    prepare_workspace_editor(cx, &handle, &session, SCRIPT_FAILING_IN_THE_MIDDLE);
    press_workspace(cx, &handle, "secondary-alt-shift-enter");

    assert!(
        !workspace_dialog_open(cx, &handle),
        "ignoring errors asks nothing"
    );
    assert_eq!(runtime::block_on(other_count(&database)), 4);
}

#[gpui_kit::test]
fn a_script_a_transaction_cannot_hold_is_asked_about_first(cx: &mut TestAppContext) {
    let (database, handle, session) = workspace_session_with_safety(cx, SafetyMode::Staged);

    prepare_workspace_editor(
        cx,
        &handle,
        &session,
        "insert into items values (3, 'gamma', 3.0, NULL);\nvacuum;",
    );
    press_workspace(cx, &handle, "secondary-shift-enter");

    assert!(
        workspace_dialog_open(cx, &handle),
        "a script with VACUUM should ask before running without a transaction"
    );
    assert_eq!(
        runtime::block_on(other_count(&database)),
        2,
        "nothing runs until the question is answered"
    );

    click_workspace(cx, &handle, "ok");
    cx.run_until_parked();
    assert_eq!(runtime::block_on(other_count(&database)), 3);
}

/// The kit gives a primary OK button the focus, so Enter would run the write
/// the question is there to hold: a second press of the run key's own key must
/// be the careful answer.
#[gpui_kit::test]
fn enter_does_not_confirm_a_held_write(cx: &mut TestAppContext) {
    let (database, handle, session) = workspace_session_with_safety(cx, SafetyMode::ConfirmWrites);

    prepare_workspace_editor(
        cx,
        &handle,
        &session,
        "insert into items values (3, 'gamma', 3.0, NULL)",
    );
    press_workspace(cx, &handle, "secondary-enter");
    assert!(workspace_dialog_open(cx, &handle));

    press_workspace(cx, &handle, "enter");
    cx.run_until_parked();

    assert!(!workspace_dialog_open(cx, &handle));
    assert_eq!(runtime::block_on(other_count(&database)), 2);
}

#[gpui_kit::test]
fn escaping_the_failure_question_rolls_back(cx: &mut TestAppContext) {
    let (database, handle, session) = workspace_session_with_safety(cx, SafetyMode::Staged);

    prepare_workspace_editor(cx, &handle, &session, SCRIPT_FAILING_IN_THE_MIDDLE);
    press_workspace(cx, &handle, "secondary-shift-enter");
    assert!(workspace_dialog_open(cx, &handle));

    press_workspace(cx, &handle, "escape");

    assert!(!workspace_dialog_open(cx, &handle));
    assert_eq!(
        runtime::block_on(other_count(&database)),
        2,
        "a question dismissed without an answer should take the careful one"
    );
    assert!(
        !session.read_with(cx, |session, cx| session.active_is_running(cx)),
        "the tab should be free to run again"
    );
}

#[gpui_kit::test]
fn a_script_runs_without_a_transaction_when_the_setting_is_off(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Settings {
            wrap_scripts_in_transaction: false,
            ..Settings::default()
        })
    });
    let (database, handle, session) = workspace_session(cx);

    let sql = "insert into items values (3, 'gamma', 3.0, NULL);\ninsert into nope values (1);";
    prepare_workspace_editor(cx, &handle, &session, sql);
    press_workspace(cx, &handle, "secondary-shift-enter");
    cx.run_until_parked();

    // The second statement fails; without the wrapping transaction the run
    // pauses to ask with the first statement already committed.
    assert!(
        workspace_dialog_open(cx, &handle),
        "the failed statement should pause the script with a question"
    );
    click_workspace(cx, &handle, "script-abort");
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(other_count(&database)),
        3,
        "the first statement should have committed without the wrapping transaction"
    );
}

#[gpui_kit::test]
fn a_script_rolls_back_a_failed_statement_by_default(cx: &mut TestAppContext) {
    let (database, handle, session) = workspace_session(cx);

    let sql = "insert into items values (3, 'gamma', 3.0, NULL);\ninsert into nope values (1);";
    prepare_workspace_editor(cx, &handle, &session, sql);
    press_workspace(cx, &handle, "secondary-shift-enter");
    cx.run_until_parked();

    // The second statement fails; the wrapping transaction rolls back the first.
    assert!(
        workspace_dialog_open(cx, &handle),
        "the failed statement should pause the script with a question"
    );
    click_workspace(cx, &handle, "script-abort");
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(other_count(&database)),
        2,
        "the wrapping transaction should have rolled back the first statement"
    );
}

fn run_status(cx: &mut TestAppContext, handle: WindowHandle<Session>, sql: &str) -> String {
    prepare_editor(cx, handle, sql, 0);
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();
    handle
        .update(cx, |session, _, cx| session.active_status_for_test(cx))
        .unwrap()
}

#[gpui_kit::test]
fn a_lone_select_stops_at_the_implicit_limit(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    cx.update(|cx| settings::update(cx, |settings| settings.implicit_limit_rows = 1));

    let status = run_status(cx, handle, "select * from items");
    assert!(
        status.starts_with("1 row in") && status.ends_with("limited to 1"),
        "the run should stop at the limit and say so: {status}"
    );

    // A limit the user wrote is theirs, whatever the setting says.
    let status = run_status(cx, handle, "select * from items limit 2");
    assert!(
        status.starts_with("2 rows in") && !status.contains("limited"),
        "an explicit LIMIT should be left alone: {status}"
    );
}

#[gpui_kit::test]
fn the_limit_checkbox_turns_the_implicit_limit_off_for_the_tab(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    cx.update(|cx| settings::update(cx, |settings| settings.implicit_limit_rows = 1));
    prepare_editor(cx, handle, "select * from items", 0);

    click_in_session(cx, handle, "implicit-limit-enabled");
    let status = run_status(cx, handle, "select * from items");
    assert!(
        status.starts_with("2 rows in"),
        "with the box cleared every row should come back: {status}"
    );
    assert!(
        cx.read(|cx| Settings::global(cx).implicit_limit),
        "the box is the tab's own, not the setting"
    );
}

#[gpui_kit::test]
fn turning_the_setting_off_lifts_the_limit(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    cx.update(|cx| {
        settings::update(cx, |settings| {
            settings.implicit_limit_rows = 1;
            settings.implicit_limit = false;
        })
    });

    let status = run_status(cx, handle, "select * from items");
    assert!(
        status.starts_with("2 rows in"),
        "a tab following the setting should not limit: {status}"
    );
}

#[gpui_kit::test]
fn a_script_after_a_limited_run_is_not_labelled_limited(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    cx.update(|cx| settings::update(cx, |settings| settings.implicit_limit_rows = 1));

    let status = run_status(cx, handle, "select * from items");
    assert!(status.ends_with("limited to 1"), "{status}");

    prepare_editor(cx, handle, "select * from items", 0);
    press(cx, handle, "secondary-shift-enter");
    cx.run_until_parked();
    let status = handle
        .update(cx, |session, _, cx| session.active_status_for_test(cx))
        .unwrap();
    assert!(
        status.starts_with("2 rows in") && !status.contains("limited"),
        "a script is never limited, so it should not say so: {status}"
    );
}

/// The active tab's editor.
fn editor_of(cx: &mut TestAppContext, handle: WindowHandle<Session>) -> Entity<QueryEditor> {
    handle
        .update(cx, |session, _, cx| session.active_editor_for_test(cx))
        .unwrap()
        .expect("a query tab has an editor")
}

#[gpui_kit::test]
fn a_syntax_error_is_marked_where_the_server_says(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    let sql = "select 1;\nselect * frm items;";
    prepare_editor(cx, handle, sql, sql.len());
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();

    let editor = editor_of(cx, handle);
    let frm = sql.find("frm").unwrap();
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.error_offset(cx), Some(frm));
        assert_eq!(
            editor.error_marks_for_test(cx),
            vec![frm..frm + 3],
            "the word is underlined"
        );
    });

    // Go to error puts the caret there.
    editor.update(cx, |editor, cx| editor.set_cursor_for_test(0, cx));
    press(cx, handle, "f8");
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.cursor_for_test(cx)),
        frm
    );

    // The next edit clears it.
    handle
        .update(cx, |_, window, cx| {
            editor.update(cx, |editor, cx| editor.set_sql("select 2", window, cx))
        })
        .unwrap();
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.error_offset(cx)),
        None
    );
}

#[gpui_kit::test]
fn a_failing_script_statement_is_marked_without_a_position(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    // "no such column" names no place, so the whole statement is marked.
    let sql = "select 1;\nselect nope from items;\nselect 3;";
    prepare_editor(cx, handle, sql, 0);
    press(cx, handle, "secondary-alt-shift-enter");
    cx.run_until_parked();

    let editor = editor_of(cx, handle);
    let start = sql.find("select nope").unwrap();
    let end = start + "select nope from items".len();
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.error_offset(cx), Some(start));
        assert_eq!(editor.error_marks_for_test(cx), vec![start..end]);
    });
}

#[gpui_kit::test]
fn the_statement_a_run_would_send_is_framed_when_there_are_several(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    let editor = editor_of(cx, handle);

    prepare_editor(cx, handle, "select 1;\nselect 2;", 12);
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.current_statement_range(cx)),
        Some(10..18)
    );

    // One statement needs no telling apart.
    prepare_editor(cx, handle, "select 1", 0);
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.current_statement_range(cx)),
        None
    );
}

#[gpui_kit::test]
fn a_scripts_result_tabs_say_what_each_result_is(cx: &mut TestAppContext) {
    let (_database, handle, session) = workspace_session_with_safety(cx, SafetyMode::AutoApply);

    prepare_workspace_editor(
        cx,
        &handle,
        &session,
        "select name from items;\n\
         update items set name = name where id = 1;\n\
         select * from itemz;",
    );
    press_workspace(cx, &handle, "secondary-alt-shift-enter");
    cx.run_until_parked();

    let labels = session.read_with(cx, |session, cx| session.result_labels_for_test(cx));
    let names: Vec<&str> = labels.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(
        names,
        ["items · 2 rows", "items · 1 updated", "Error"],
        "each tab names its table and count, and a skipped failure says so"
    );
    assert!(
        labels[1]
            .1
            .starts_with("update items set name = name where id = 1"),
        "the tooltip carries the statement: {:?}",
        labels[1].1
    );
}

#[gpui_kit::test]
fn a_failed_run_in_front_is_not_raised_as_a_toast_too(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    crate::ui::take_raised_errors_for_test();

    prepare_editor(cx, handle, "select * from not_a_table", 0);
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();
    assert!(
        crate::ui::take_raised_errors_for_test().is_empty(),
        "the pane already shows the error"
    );

    // A session behind another workspace tab has nowhere visible to say it,
    // so the toast names the tab.
    handle
        .update(cx, |session, _, _| session.set_in_front(false))
        .unwrap();
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();
    let raised = crate::ui::take_raised_errors_for_test();
    assert_eq!(raised.len(), 1, "{raised:?}");
    assert!(raised[0].starts_with("Error in Query 1: "), "{raised:?}");
}

#[gpui_kit::test]
fn a_run_counts_its_time_only_while_it_runs(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    let ticking = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        handle
            .update(cx, |session, _, cx| {
                session.active_clock_ticking_for_test(cx)
            })
            .unwrap()
    };
    assert!(!ticking(cx), "an idle tab has no clock running");

    handle
        .update(cx, |session, _, cx| session.mark_running_for_test(cx))
        .unwrap();
    assert!(ticking(cx), "a run in flight repaints once a second");

    // Cancelling ends the run, and the repaint with it.
    press(cx, handle, "secondary-.");
    assert!(
        !ticking(cx),
        "nothing keeps repainting once the run is over"
    );
}

#[gpui_kit::test]
fn page_up_steps_the_query_limit_by_ten_once(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    prepare_editor(cx, handle, "select * from items", 0);

    let rows = |cx: &mut TestAppContext| {
        handle
            .update(cx, |session, _, cx| session.limit_rows_for_test(cx))
            .unwrap()
    };
    assert_eq!(rows(cx), Some(500));

    handle
        .update(cx, |session, window, cx| {
            session.focus_limit_input_for_test(window, cx)
        })
        .unwrap();

    // Page Up arrives as ten step events; the count moves by ten, once.
    press(cx, handle, "pageup");
    cx.run_until_parked();
    assert_eq!(rows(cx), Some(510));

    press(cx, handle, "up");
    cx.run_until_parked();
    assert_eq!(rows(cx), Some(511));

    press(cx, handle, "pagedown");
    cx.run_until_parked();
    assert_eq!(rows(cx), Some(501));
}
