//! Editing a query tab's result: which results can be written back, and
//! what writing them does.

use super::*;
use crate::ui::result_edits::EditState;

/// What the active tab's result allows, once the catalog has answered.
fn edit_state(cx: &mut TestAppContext, handle: WindowHandle<Session>) -> EditState {
    let (edits, _) = result_edits(cx, handle);
    edits.read_with(cx, |edits, _| edits.state().clone())
}

fn read_only_reason(cx: &mut TestAppContext, handle: WindowHandle<Session>) -> String {
    match edit_state(cx, handle) {
        EditState::ReadOnly(reason) => reason,
        other => panic!("expected a read-only result, got {other:?}"),
    }
}

fn target(
    cx: &mut TestAppContext,
    handle: WindowHandle<Session>,
) -> crate::db::result_edit::EditTarget {
    match edit_state(cx, handle) {
        EditState::Editable(target) => target,
        other => panic!("expected an editable result, got {other:?}"),
    }
}

#[gpui_kit::test]
fn a_select_from_one_keyed_table_is_written_back_on_apply(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);
    run_sql(cx, handle, "select id, name from items order by id");

    let target = target(cx, handle);
    assert_eq!(target.table, "items");
    assert!(target.rows, "one table's rows can be added and deleted");

    let (edits, grid) = result_edits(cx, handle);
    stage_grid_cell(cx, &grid, 0, 1, "renamed");
    focus_grid_entity(cx, &grid);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("renamed".to_string()),
        "Apply should write the edited cell to its row"
    );
    grid.read_with(cx, |grid, cx| {
        assert!(
            grid.staged(cx).is_empty(),
            "a written edit is no longer staged"
        );
        assert_eq!(grid.cell_for_test(0, 1, cx), Some("renamed".into()));
    });
    let (notice, error) = edits.read_with(cx, |edits, _| edits.notice_for_test());
    assert_eq!(error, None);
    assert_eq!(notice.as_deref(), Some("Wrote 1 edited row"));
}

#[gpui_kit::test]
fn an_alias_still_writes_the_column_it_came_from(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);
    run_sql(
        cx,
        handle,
        "select id as item, name as label from items order by id",
    );

    let (_, grid) = result_edits(cx, handle);
    stage_grid_cell(cx, &grid, 0, 1, "via alias");
    focus_grid_entity(cx, &grid);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("via alias".to_string())
    );
}

#[gpui_kit::test]
fn a_result_without_the_key_says_which_columns_to_add(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    run_sql(cx, handle, "select name from items");

    let reason = read_only_reason(cx, handle);
    assert!(reason.contains("primary key of items (id)"), "{reason}");
    let (_, grid) = result_edits(cx, handle);
    assert!(!grid.read_with(cx, |grid, cx| grid.is_field_editable(0, 0, cx)));
}

#[gpui_kit::test]
fn collapsed_rows_are_read_only(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    run_sql(cx, handle, "select count(*) from items");
    let reason = read_only_reason(cx, handle);
    assert!(reason.contains("count()"), "{reason}");

    run_sql(cx, handle, "select distinct id, name from items");
    let reason = read_only_reason(cx, handle);
    assert!(reason.contains("DISTINCT"), "{reason}");

    run_sql(
        cx,
        handle,
        "select id, name from items union select id, name from items",
    );
    let reason = read_only_reason(cx, handle);
    assert!(reason.contains("UNION"), "{reason}");
}

#[gpui_kit::test]
fn a_computed_column_is_read_only_beside_editable_ones(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    run_sql(
        cx,
        handle,
        "select id, name, upper(name) as shout from items order by id",
    );

    let target = target(cx, handle);
    assert_eq!(target.columns[2], None);
    let (_, grid) = result_edits(cx, handle);
    grid.read_with(cx, |grid, cx| {
        assert!(grid.is_field_editable(0, 1, cx), "name maps back to items");
        assert!(
            !grid.is_field_editable(0, 2, cx),
            "an expression is read-only"
        );
    });
}

#[gpui_kit::test]
fn a_join_edits_one_tables_columns_and_no_rows(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);
    run_external(
        &database,
        "create table tags (id integer primary key, item_id integer, label text); \
         insert into tags values (10, 1, 'fast'), (11, 1, 'red')",
    );
    run_sql(
        cx,
        handle,
        "select t.id, t.label, i.name from tags t join items i on i.id = t.item_id order by t.id",
    );

    let target = target(cx, handle);
    assert_eq!(target.table, "tags");
    assert!(!target.rows, "a join has no one row to add or delete");
    let (_, grid) = result_edits(cx, handle);
    grid.read_with(cx, |grid, cx| {
        assert!(grid.is_field_editable(0, 1, cx), "the tag's own label");
        assert!(
            !grid.is_field_editable(0, 2, cx),
            "the item's name is another table's"
        );
        assert!(!grid.can_change_rows(cx));
    });

    stage_grid_cell(cx, &grid, 1, 1, "blue");
    focus_grid_entity(cx, &grid);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();

    let label = runtime::block_on(async {
        let connection = Connection::open(database.config(), None).await.unwrap();
        let result = connection
            .run_query("select label from tags where id = 11")
            .await
            .unwrap();
        connection.close().await;
        result.rows[0][0].clone()
    });
    assert_eq!(label.as_deref(), Some("blue"));
}

#[gpui_kit::test]
fn a_self_join_is_read_only(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    run_sql(
        cx,
        handle,
        "select a.id, a.name, b.id, b.name from items a join items b on a.id = b.id",
    );
    let reason = read_only_reason(cx, handle);
    assert!(reason.contains("more than once"), "{reason}");
}

#[gpui_kit::test]
fn a_new_row_and_a_deletion_are_written_together(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);
    run_sql(cx, handle, "select id, name from items order by id");

    let (edits, grid) = result_edits(cx, handle);
    // Row 2 (id 2) goes, and a new row comes.
    grid.update(cx, |grid, cx| {
        grid.pick_row_for_test(1, cx);
        grid.delete_selected(cx);
        grid.add_draft(cx);
    });
    stage_grid_cell(cx, &grid, 2, 1, "gamma");
    focus_grid_entity(cx, &grid);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();

    assert!(runtime::block_on(id_of(&database, "gamma")).is_some());
    let remaining = runtime::block_on(async {
        let connection = Connection::open(database.config(), None).await.unwrap();
        let result = connection
            .run_query("select count(*) from items where id = 2")
            .await
            .unwrap();
        connection.close().await;
        result.rows[0][0].clone()
    });
    assert_eq!(remaining.as_deref(), Some("0"), "row 2 was deleted");
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.row_count_for_test(cx), 1, "the deleted row is gone");
        assert_eq!(grid.pending(cx), 0);
    });
    let (notice, _) = edits.read_with(cx, |edits, _| edits.notice_for_test());
    assert!(
        notice
            .as_deref()
            .is_some_and(|notice| notice.contains("run the query again")),
        "{notice:?}"
    );
    // The tab keeps the rows as written: the shown result is one row now.
    handle
        .update(cx, |session, _, cx| {
            let panel = session.active_panel_for_test().unwrap();
            assert_eq!(panel.read(cx).shown_result_rows_for_test(), Some(1));
        })
        .unwrap();
}

#[gpui_kit::test]
fn a_run_is_refused_while_the_result_has_staged_changes(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    run_sql(cx, handle, "select id, name from items order by id");

    let (_, grid) = result_edits(cx, handle);
    stage_grid_cell(cx, &grid, 0, 1, "pending");
    focus_grid_entity(cx, &grid);

    run_sql(cx, handle, "select 1");
    let status = handle
        .update(cx, |session, _, cx| session.active_status_for_test(cx))
        .unwrap();
    assert!(status.contains("staged changes"), "{status}");
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.pending(cx), 1, "the staged edit is still there");
    });
    let dirty = handle
        .update(cx, |session, _, cx| session.tab_is_dirty_for_test(0, cx))
        .unwrap();
    assert!(dirty, "closing the tab would lose the edit, so it asks");
}

#[gpui_kit::test]
fn commit_is_refused_while_the_result_has_staged_changes(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);
    run_sql(cx, handle, "begin");
    run_sql(cx, handle, "select id, name from items order by id");

    let (_, grid) = result_edits(cx, handle);
    stage_grid_cell(cx, &grid, 0, 1, "pending");
    focus_grid_entity(cx, &grid);
    click_in_session(cx, handle, "transaction-commit");
    cx.run_until_parked();

    let status = handle
        .update(cx, |session, _, cx| session.active_status_for_test(cx))
        .unwrap();
    assert!(status.contains("staged changes"), "{status}");
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.pending(cx), 1, "the staged edit is still there");
    });
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string())
    );
}

#[gpui_kit::test]
fn a_result_takes_no_edits_while_a_run_will_replace_it(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    run_sql(cx, handle, "select id, name from items order by id");

    let (edits, grid) = result_edits(cx, handle);
    edits.update(cx, |edits, cx| edits.set_run_pending(true, cx));
    assert!(!grid.read_with(cx, |grid, cx| grid.is_field_editable(0, 1, cx)));

    edits.update(cx, |edits, cx| edits.set_run_pending(false, cx));
    assert!(grid.read_with(cx, |grid, cx| grid.is_field_editable(0, 1, cx)));
    stage_grid_cell(cx, &grid, 0, 1, "after");
    focus_grid_entity(cx, &grid);
    grid.read_with(cx, |grid, cx| assert_eq!(grid.pending(cx), 1));

    // Held again, the staged edit stays, and undo does not reach it.
    edits.update(cx, |edits, cx| edits.set_run_pending(true, cx));
    grid.update(cx, |grid, cx| grid.undo(cx));
    grid.read_with(cx, |grid, cx| assert_eq!(grid.pending(cx), 1));
}

#[gpui_kit::test]
fn switching_results_during_a_run_keeps_the_hold(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    prepare_editor(
        cx,
        handle,
        "select id, name from items order by id;\nselect id, name from items where id = 1;",
        0,
    );
    press(cx, handle, "secondary-shift-enter");
    cx.run_until_parked();

    let (edits, grid) = result_edits(cx, handle);
    edits.update(cx, |edits, cx| edits.set_run_pending(true, cx));
    handle
        .update(cx, |session, _, cx| session.pick_result_for_test(0, cx))
        .unwrap();
    cx.run_until_parked();
    assert!(
        !grid.read_with(cx, |grid, cx| grid.is_field_editable(0, 1, cx)),
        "the result a run will replace takes no edits, whichever one is shown"
    );

    edits.update(cx, |edits, cx| edits.set_run_pending(false, cx));
    assert!(grid.read_with(cx, |grid, cx| grid.is_field_editable(0, 1, cx)));
}

#[gpui_kit::test]
fn confirm_writes_holds_the_write_for_an_answer(cx: &mut TestAppContext) {
    let (database, handle) = session_with_safety(cx, SafetyMode::ConfirmWrites);
    run_sql(cx, handle, "select id, name from items order by id");

    let (edits, grid) = result_edits(cx, handle);
    stage_grid_cell(cx, &grid, 0, 1, "careful");
    focus_grid_entity(cx, &grid);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string()),
        "nothing is written before the answer"
    );

    click_in_session(cx, handle, "confirm-result-write");
    cx.run_until_parked();
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("careful".to_string())
    );
    let (_, error) = edits.read_with(cx, |edits, _| edits.notice_for_test());
    assert_eq!(error, None);
}

#[gpui_kit::test]
fn a_read_only_connection_offers_no_edits(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_safety(cx, SafetyMode::ReadOnly);
    run_sql(cx, handle, "select id, name from items order by id");

    assert_eq!(edit_state(cx, handle), EditState::None);
    let (_, grid) = result_edits(cx, handle);
    assert!(!grid.read_with(cx, |grid, cx| grid.is_field_editable(0, 1, cx)));
}

#[gpui_kit::test]
fn auto_apply_writes_a_result_row_when_the_selection_leaves_it(cx: &mut TestAppContext) {
    let (database, handle) = session_with_safety(cx, SafetyMode::AutoApply);
    run_sql(cx, handle, "select id, name from items order by id");

    let (_, grid) = result_edits(cx, handle);
    stage_grid_cell(cx, &grid, 0, 1, "on leave");
    grid.update(cx, |grid, cx| grid.select_cell_for_test(1, 1, cx));
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("on leave".to_string())
    );
}

#[gpui_kit::test]
fn undo_takes_back_a_staged_result_edit(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    run_sql(cx, handle, "select id, name from items order by id");

    let (_, grid) = result_edits(cx, handle);
    stage_grid_cell(cx, &grid, 0, 1, "oops");
    focus_grid_entity(cx, &grid);
    press(cx, handle, "secondary-z");
    cx.run_until_parked();

    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.pending(cx), 0);
        assert_eq!(grid.cell_for_test(0, 1, cx), Some("alpha".into()));
    });
}

/// A result keeps the session that read it. Once the tab has let that
/// session go and a fresh one has answered on its connection — as another
/// tab sharing it would open — switching back to one of the earlier results
/// and applying an edit is refused, rather than written on the fresh session
/// outside whatever transaction the rows were read in.
#[gpui_kit::test]
fn an_earlier_result_is_not_written_on_a_session_opened_since(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);
    prepare_editor(
        cx,
        handle,
        "select id, name from items order by id;\nselect id, name from items order by id desc;",
        0,
    );
    press(cx, handle, "secondary-shift-enter");
    cx.run_until_parked();

    // The connection goes, and a run from another tab sharing it opens the
    // next one.
    let pin = handle
        .read_with(cx, |session, cx| session.active_pin_for_test(cx))
        .unwrap()
        .expect("the tab ran on its own connection");
    runtime::block_on(async {
        pin.lock().await.expect("lock").discard();
        pin.clone()
            .run_query_with("select 1", &[])
            .await
            .expect("a fresh session");
    });

    handle
        .update(cx, |session, _, cx| session.pick_result_for_test(1, cx))
        .unwrap();
    cx.run_until_parked();
    let target = target(cx, handle);
    assert_eq!(target.table, "items");

    let (edits, grid) = result_edits(cx, handle);
    stage_grid_cell(cx, &grid, 0, 1, "too late");
    focus_grid_entity(cx, &grid);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();

    let (_, error) = edits.read_with(cx, |edits, _| edits.notice_for_test());
    let error = error.expect("the write should be refused");
    assert!(error.contains("read on"), "{error}");
    for id in [1, 2] {
        assert_ne!(
            runtime::block_on(name_of(&database, id)),
            Some("too late".to_string()),
            "nothing should be written"
        );
    }
    assert!(
        grid.read_with(cx, |grid, cx| !grid.staged(cx).is_empty()),
        "the edit stays staged, to be discarded"
    );
}
