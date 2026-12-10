//! Typing into a cell: what is staged, what is written, and when.

use super::*;

#[gpui_kit::test]
fn a_table_with_a_primary_key_can_be_edited(cx: &mut TestAppContext) {
    let (_database, _handle, view) = table_view(cx);
    cx.run_until_parked();

    view.update(cx, |view, cx| {
        assert_eq!(
            view.row_key_for_test(),
            Some(crate::db::RowKey::Columns(vec!["id".to_string()])),
            "items is keyed by its primary key"
        );
        assert!(view.is_editable_for_test());
        assert!(view.grid_for_test().read(cx).editable_for_test(cx));
    });
}

#[gpui_kit::test]
fn leaving_the_row_writes_it_on_an_auto_apply_connection(cx: &mut TestAppContext) {
    let (database, _handle, view) = table_view_with_safety(cx, SafetyMode::AutoApply);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "renamed");
    let grid = view.read_with(cx, |view, _| view.grid_for_test());

    // Moving the selection to another row is what applies the edit, the way a
    // form field applies when you tab out of it.
    grid.update(cx, |grid, cx| grid.select_cell_for_test(1, 1, cx));
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("renamed".to_string()),
        "leaving the row should have written it"
    );
    assert!(
        view.read_with(cx, |view, cx| view
            .grid_for_test()
            .read(cx)
            .staged(cx)
            .is_empty()),
        "a written row should no longer be staged"
    );
}

#[gpui_kit::test]
fn leaving_the_row_keeps_the_edit_on_a_staged_connection(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view_with_safety(cx, SafetyMode::Staged);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "renamed");
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    grid.update(cx, |grid, cx| grid.select_cell_for_test(1, 1, cx));
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string()),
        "a staged connection must not write until the edit is applied"
    );
    assert_eq!(
        view.read_with(cx, |view, cx| view
            .grid_for_test()
            .read(cx)
            .staged(cx)
            .len()),
        1,
        "the edit should still be waiting"
    );

    // The edit is still there to apply by hand.
    focus_grid(cx, &view);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("renamed".to_string()),
        "applying by hand should write the staged row"
    );
}

#[gpui_kit::test]
fn applying_with_secondary_s_writes_the_row(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "applied");
    focus_grid(cx, &view);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("applied".to_string()),
        "the save key should write a table tab's staged edits"
    );
}

#[gpui_kit::test]
fn discarding_reverts_staged_edits_without_writing(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "thrown away");
    focus_grid(cx, &view);
    press(cx, handle, "secondary-alt-z");
    cx.run_until_parked();

    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    grid.read_with(cx, |grid, cx| {
        assert!(grid.staged(cx).is_empty(), "discard should drop the edits");
        assert_eq!(
            grid.cell_for_test(0, 1, cx),
            Some("alpha".to_string()),
            "the cell should show the loaded value again"
        );
    });
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string()),
        "discard must not write anything"
    );
}

#[gpui_kit::test]
fn discarding_several_rows_asks_first_and_command_z_undoes_only_one(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "first");
    stage_cell(cx, &view, 1, 1, "second");
    let grid = view.read_with(cx, |view, _| view.grid_for_test());

    // ⌘Z takes back the last edit, as it does everywhere else; it does not
    // throw a table's edits away. Redo puts it back.
    focus_grid(cx, &view);
    press(cx, handle, "secondary-z");
    cx.run_until_parked();
    assert_eq!(grid.read_with(cx, |grid, cx| grid.staged(cx).len()), 1);
    press(cx, handle, "secondary-shift-z");
    cx.run_until_parked();
    assert_eq!(grid.read_with(cx, |grid, cx| grid.staged(cx).len()), 2);

    // The discard key asks when more than one row would be lost…
    focus_grid(cx, &view);
    press(cx, handle, "secondary-alt-z");
    cx.run_until_parked();
    assert_eq!(
        grid.read_with(cx, |grid, cx| grid.staged(cx).len()),
        2,
        "nothing should be dropped before the question is answered"
    );

    // …and drops them all once the user says so.
    click_in_session(cx, handle, "discard-and-continue");
    cx.run_until_parked();
    assert!(grid.read_with(cx, |grid, cx| grid.staged(cx).is_empty()));
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string()),
        "discard must not write anything"
    );
}

#[gpui_kit::test]
fn discarding_counts_the_cell_still_being_typed_into(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    // One row staged, a second still in the open cell editor: two rows
    // would be lost, so the key asks rather than dropping both.
    stage_cell(cx, &view, 0, 1, "first");
    stage_cell(cx, &view, 1, 1, "second");
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    assert!(grid.read_with(cx, |grid, cx| grid.editing_for_test(cx).is_some()));
    press(cx, handle, "secondary-alt-z");
    cx.run_until_parked();
    assert_eq!(
        grid.read_with(cx, |grid, cx| grid.staged(cx).len()),
        2,
        "the open editor's row should count toward the question"
    );
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string())
    );
}

#[gpui_kit::test]
fn setting_a_cell_to_null_writes_null(cx: &mut TestAppContext) {
    let (database, _handle, view) = table_view(cx);
    cx.run_until_parked();

    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    grid.downgrade()
        .update_in(cx, |grid, window, cx| {
            grid.select_cell_for_test(0, 1, cx);
            grid.set_null(window, cx);
        })
        .unwrap();
    view.update(cx, |view, cx| view.commit(cx));
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        None,
        "the set null command should store SQL NULL"
    );
}

#[gpui_kit::test]
fn a_table_without_a_primary_key_is_written_by_rowid(cx: &mut TestAppContext) {
    let (database, _handle, view) = table_view_on(
        cx,
        "notes",
        "create table notes (body text); insert into notes values ('first')",
    );
    cx.run_until_parked();

    view.update(cx, |view, cx| {
        assert_eq!(
            view.row_key_for_test(),
            Some(crate::db::RowKey::RowId("rowid")),
            "a table with no primary key falls back to the engine's row id"
        );
        assert!(view.is_editable_for_test());
        assert_eq!(
            view.query(cx),
            "select rowid, * from notes limit 500 offset 0",
            "the row id has to be asked for by name: select * leaves it out"
        );
        // It is asked for so rows can be addressed, not so it can be shown.
        assert_eq!(
            view.grid_for_test().read(cx).cell_for_test(0, 0, cx),
            Some("first".to_string()),
            "the row id column should be taken back out before the grid sees it"
        );
    });

    stage_cell(cx, &view, 0, 0, "rewritten");
    view.update(cx, |view, cx| view.commit(cx));
    cx.run_until_parked();

    let body = runtime::block_on(async {
        let connection = Connection::open(database.config(), None)
            .await
            .expect("could not reopen the test database");
        let result = connection
            .run_query("select body from notes")
            .await
            .expect("could not read the row");
        connection.close().await;
        result.rows[0][0].clone()
    });
    assert_eq!(
        body,
        Some("rewritten".to_string()),
        "a row addressed by its row id should still be written"
    );
}

#[gpui_kit::test]
fn a_binary_cell_cannot_be_typed_into(cx: &mut TestAppContext) {
    let (_database, _handle, view) = table_view(cx);
    cx.run_until_parked();

    // `payload` is a BLOB, and the grid only holds a description of it.
    stage_cell(cx, &view, 0, 3, "not a blob");

    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    grid.read_with(cx, |grid, cx| {
        assert!(
            grid.staged(cx).is_empty(),
            "a value the grid never read back must not be writable"
        );
        assert_eq!(
            grid.cell_for_test(0, 3, cx),
            Some("<3 bytes>".to_string()),
            "the cell should still show what the driver said about it"
        );
    });
}

#[gpui_kit::test]
fn escape_closes_the_editor_without_staging(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "abandoned");
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    assert_eq!(
        grid.read_with(cx, |grid, cx| grid.editing_for_test(cx)),
        Some((0, 1)),
        "the editor should be open on the cell when escape arrives"
    );

    press(cx, handle, "escape");
    cx.run_until_parked();

    grid.read_with(cx, |grid, cx| {
        assert!(
            grid.staged(cx).is_empty(),
            "escape should throw away what was being typed"
        );
        assert_eq!(
            grid.cell_for_test(0, 1, cx),
            Some("alpha".to_string()),
            "the cell should show the loaded value again"
        );
    });
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string()),
        "a cancelled edit must not reach the server"
    );
}

#[gpui_kit::test]
fn a_row_that_changed_underneath_is_reported_rather_than_written(cx: &mut TestAppContext) {
    let (database, _handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "too late");
    // The row is gone by the time the write runs, so nothing matches it.
    run_external(&database, "delete from items where id = 1");

    view.update(cx, |view, cx| view.commit(cx));
    cx.run_until_parked();

    let error = view
        .read_with(cx, |view, _| view.error_for_test())
        .expect("a write that matched no rows should be reported");
    assert!(
        error.contains("matched 0 rows"),
        "the error should say what the write did: {error}"
    );
    assert!(
        !view.read_with(cx, |view, cx| view
            .grid_for_test()
            .read(cx)
            .staged(cx)
            .is_empty()),
        "a write that failed should leave the edit staged to retry"
    );
}

#[gpui_kit::test]
fn typing_null_means_sql_null_only_when_the_setting_says_so(cx: &mut TestAppContext) {
    let (database, _handle, view) = table_view(cx);
    cx.run_until_parked();

    // On by default: typing null means SQL NULL.
    stage_cell(cx, &view, 0, 1, "null");
    view.update(cx, |view, cx| view.commit(cx));
    cx.run_until_parked();
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        None,
        "with the setting on, typing null stores SQL NULL"
    );

    // Off: an edit means the four characters that were typed.
    cx.update(|cx| settings::update(cx, |settings| settings.coerce_null_literal = false));
    stage_cell(cx, &view, 0, 1, "NULL");
    view.update(cx, |view, cx| view.commit(cx));
    cx.run_until_parked();
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("NULL".to_string()),
        "with the setting off, NULL is text"
    );

    // The settings file is shared, so leave it as the default found it.
    cx.update(|cx| settings::update(cx, |settings| settings.coerce_null_literal = true));
}

#[gpui_kit::test]
fn a_keyword_literal_runs_as_sql_instead_of_being_stored_as_text(cx: &mut TestAppContext) {
    let (database, _handle, view) = table_view(cx);
    cx.run_until_parked();

    // Case does not matter, and neither does surrounding whitespace: both are
    // trimmed away before the keyword is recognized.
    stage_cell(cx, &view, 0, 1, "  current_timestamp  ");
    view.update(cx, |view, cx| view.commit(cx));
    cx.run_until_parked();

    let stored = runtime::block_on(name_of(&database, 1))
        .expect("current_timestamp should have written a value");
    assert_ne!(
        stored, "current_timestamp",
        "the keyword should run as SQL rather than being stored as its own text"
    );
    assert_eq!(
        stored.len(),
        19,
        "should look like a `YYYY-MM-DD HH:MM:SS` timestamp: {stored}"
    );
}

#[gpui_kit::test]
fn enter_opens_the_editor_on_the_selected_cell(cx: &mut TestAppContext) {
    let (_database, handle, view) = table_view(cx);
    cx.run_until_parked();

    select_cell(cx, &view, 0, 1);
    press(cx, handle, "enter");
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, cx| view
            .grid_for_test()
            .read(cx)
            .editing_for_test(cx)),
        Some((0, 1)),
        "enter should open the editor on the selected cell"
    );
}

#[gpui_kit::test]
fn applying_while_typing_folds_the_cell_in(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    // The editor keeps the focus here, so the save key has to reach the table
    // view from inside the input rather than from the grid.
    stage_cell(cx, &view, 0, 1, "mid-edit");
    press(cx, handle, "secondary-s");
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("mid-edit".to_string()),
        "applying while a cell is open should write what is being typed"
    );
}

#[gpui_kit::test]
fn the_null_shortcut_stages_sql_null(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    select_cell(cx, &view, 0, 1);
    press(cx, handle, "secondary-shift-n");
    cx.run_until_parked();

    view.update(cx, |view, cx| view.commit(cx));
    cx.run_until_parked();

    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        None,
        "the null shortcut should stage SQL NULL"
    );
}

/// The `a`, `b`, and `c` columns of the `sheet` table, row by row.
async fn sheet_of(database: &TempDatabase) -> Vec<Vec<Option<String>>> {
    let connection = Connection::open(database.config(), None)
        .await
        .expect("could not reopen the test database");
    let result = connection
        .run_query("select a, b, c from sheet order by id")
        .await
        .expect("could not read the sheet");
    connection.close().await;
    result.rows
}

fn sheet_view(
    cx: &mut TestAppContext,
) -> (
    TempDatabase,
    gpui_kit::WindowHandle<Session>,
    gpui_kit::Entity<crate::ui::table_view::TableView>,
) {
    let (database, handle, view) = table_view_on(
        cx,
        "sheet",
        "CREATE TABLE sheet (id INTEGER PRIMARY KEY, a TEXT, b TEXT, c TEXT)",
    );
    run_external(
        &database,
        "INSERT INTO sheet VALUES (1, 'x', 'x', 'x'), (2, 'y', 'y', 'y')",
    );
    view.update(cx, |view, cx| view.reload(cx));
    cx.run_until_parked();
    (database, handle, view)
}

#[gpui_kit::test]
fn typing_on_a_selected_cell_opens_its_editor_with_what_was_typed(cx: &mut TestAppContext) {
    let (_database, handle, view) = sheet_view(cx);
    select_cell(cx, &view, 0, 1);

    press(cx, handle, "a");
    press(cx, handle, "b");
    press(cx, handle, "c");
    cx.run_until_parked();

    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.editing_for_test(cx), Some((0, 1)));
        assert_eq!(
            grid.editor_value_for_test(cx),
            "abc",
            "the typed key replaces the value"
        );
    });
}

#[gpui_kit::test]
fn pasting_a_block_stages_every_cell_and_apply_writes_them(cx: &mut TestAppContext) {
    let (database, handle, view) = sheet_view(cx);
    select_cell(cx, &view, 0, 1);

    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
        "1a\t1b\t1c\n2a\t2b\t2c\n".into(),
    ));
    press(cx, handle, "secondary-v");
    cx.run_until_parked();

    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    let staged = grid.read_with(cx, |grid, cx| grid.staged(cx));
    assert_eq!(staged.iter().map(|row| row.cells.len()).sum::<usize>(), 6);
    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test())
            .as_deref(),
        Some("Pasted 6 cells")
    );
    assert_eq!(
        runtime::block_on(sheet_of(&database))[0],
        [Some("x".into()), Some("x".into()), Some("x".into())],
        "pasting stages; it does not write"
    );

    focus_grid(cx, &view);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();
    assert_eq!(
        runtime::block_on(sheet_of(&database)),
        [
            [Some("1a".into()), Some("1b".into()), Some("1c".into())],
            [Some("2a".into()), Some("2b".into()), Some("2c".into())],
        ]
    );
}

#[gpui_kit::test]
fn discarding_drops_a_paste(cx: &mut TestAppContext) {
    let (database, handle, view) = sheet_view(cx);
    select_cell(cx, &view, 1, 0);

    // Two rows from the last one, starting on `id`: the second row has
    // nowhere to go.
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
        "3\tNULL\t\nlost\n".into(),
    ));
    press(cx, handle, "secondary-v");
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test())
            .as_deref(),
        Some("Pasted 3 cells; 1 cell past the last row or column, left out")
    );
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    grid.read_with(cx, |grid, cx| {
        // An empty field is a NULL, the way a copied NULL comes back.
        assert_eq!(grid.cell_for_test(1, 2, cx), None);
        // The text NULL is text: it is what the grid copies for a text cell
        // holding those letters, whatever typing NULL does.
        assert_eq!(grid.cell_for_test(1, 1, cx).as_deref(), Some("NULL"));
    });

    press(cx, handle, "secondary-alt-z");
    cx.run_until_parked();
    assert!(grid.read_with(cx, |grid, cx| grid.staged(cx).is_empty()));
    assert_eq!(
        runtime::block_on(sheet_of(&database))[1],
        [Some("y".into()), Some("y".into()), Some("y".into())]
    );
}

#[gpui_kit::test]
fn a_query_result_ignores_typing_and_paste(cx: &mut TestAppContext) {
    cx.update(|cx| {
        init_ui(cx);
        crate::keymap::bind(cx);
    });
    let handle = cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), |window, cx| {
        crate::ui::data_grid::DataGrid::new(Engine::Sqlite, window, cx)
    });
    handle
        .update(cx, |grid, window, cx| {
            grid.set_result(result_fixture(), cx);
            grid.focus_for_test(window, cx);
        })
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    handle
        .update(cx, |grid, _, cx| grid.select_cell_for_test(0, 0, cx))
        .unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.press("a", cx);
    })
    .unwrap();
    handle
        .update(cx, |grid, window, cx| {
            assert_eq!(grid.paste("z", window, cx).staged, 0);
            assert_eq!(grid.editing_for_test(cx), None);
            assert!(grid.staged(cx).is_empty());
        })
        .unwrap();
}

#[gpui_kit::test]
fn the_row_menu_edits_nulls_and_reverts_a_cell(cx: &mut TestAppContext) {
    use crate::ui::data_grid::MenuCommand;
    let (_database, _handle, view) = sheet_view(cx);
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    let run = |cx: &mut TestAppContext, command| {
        grid.downgrade()
            .update_in(cx, |grid, window, cx| {
                grid.run_menu_command(command, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
    };

    run(cx, MenuCommand::Edit(1, 2));
    assert_eq!(
        grid.read_with(cx, |grid, cx| grid.editing_for_test(cx)),
        Some((1, 2))
    );
    focus_grid(cx, &view);

    run(cx, MenuCommand::SetNull(0, 1));
    run(cx, MenuCommand::SetNull(0, 2));
    assert_eq!(
        grid.read_with(cx, |grid, cx| grid.cell_for_test(0, 1, cx)),
        None
    );

    // One cell back, the other still staged.
    run(cx, MenuCommand::Revert(0, 1));
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.cell_for_test(0, 1, cx).as_deref(), Some("x"));
        assert_eq!(grid.cell_for_test(0, 2, cx), None);
    });

    // And the row's lot.
    run(cx, MenuCommand::RevertRow(0));
    assert!(grid.read_with(cx, |grid, cx| grid.staged(cx).is_empty()));
}

#[gpui_kit::test]
fn duplicating_a_row_stages_a_new_row_without_its_key(cx: &mut TestAppContext) {
    let (database, handle, view) = sheet_view(cx);
    let grid = view.read_with(cx, |view, _| view.grid_for_test());

    grid.downgrade()
        .update_in(cx, |grid, window, cx| {
            grid.run_menu_command(crate::ui::data_grid::MenuCommand::Duplicate(1), window, cx)
        })
        .unwrap();
    cx.run_until_parked();

    let drafts = grid.read_with(cx, |grid, cx| grid.drafts(cx));
    assert_eq!(
        drafts,
        [vec![
            (1, Some("y".to_string())),
            (2, Some("y".to_string())),
            (3, Some("y".to_string())),
        ]],
        "the key column is left for the server to fill"
    );

    focus_grid(cx, &view);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();
    assert_eq!(runtime::block_on(sheet_of(&database)).len(), 3);
}

#[gpui_kit::test]
fn undo_and_redo_step_through_staged_edits(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "first");
    stage_cell(cx, &view, 1, 1, "second");
    focus_grid(cx, &view);
    let grid = view.read_with(cx, |view, _| view.grid_for_test());

    press(cx, handle, "secondary-z");
    cx.run_until_parked();
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.cell_for_test(0, 1, cx), Some("first".into()));
        assert_eq!(
            grid.cell_for_test(1, 1, cx),
            None,
            "the second edit is undone"
        );
        assert_eq!(grid.pending(cx), 1);
        assert!(grid.can_redo());
    });

    press(cx, handle, "secondary-z");
    cx.run_until_parked();
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.pending(cx), 0, "both edits are undone");
        assert_eq!(grid.cell_for_test(0, 1, cx), Some("alpha".into()));
        assert!(!grid.can_undo());
    });

    press(cx, handle, "secondary-shift-z");
    cx.run_until_parked();
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.cell_for_test(0, 1, cx), Some("first".into()));
        assert_eq!(grid.pending(cx), 1, "redo puts the first edit back");
    });

    // Nothing reaches the server either way.
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string())
    );
}

#[gpui_kit::test]
fn undo_brings_back_deleted_and_new_rows(cx: &mut TestAppContext) {
    let (_database, handle, view) = table_view(cx);
    cx.run_until_parked();
    let grid = view.read_with(cx, |view, _| view.grid_for_test());

    grid.update(cx, |grid, cx| {
        grid.pick_row_for_test(0, cx);
        grid.delete_selected(cx);
        grid.add_draft(cx);
    });
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.pending_counts(cx), (0, 1, 1))
    });

    focus_grid(cx, &view);
    press(cx, handle, "secondary-z");
    cx.run_until_parked();
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.pending_counts(cx), (0, 0, 1), "the new row is gone");
        assert_eq!(grid.row_count_for_test(cx), 2);
    });

    press(cx, handle, "secondary-z");
    cx.run_until_parked();
    grid.read_with(cx, |grid, cx| {
        assert_eq!(
            grid.pending_counts(cx),
            (0, 0, 0),
            "the row is no longer deleted"
        );
    });
}

#[gpui_kit::test]
fn undo_never_reaches_past_a_write(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "written");
    focus_grid(cx, &view);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();

    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    assert!(!grid.read_with(cx, |grid, _| grid.can_undo()));
    press(cx, handle, "secondary-z");
    cx.run_until_parked();
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.cell_for_test(0, 1, cx), Some("written".into()));
        assert_eq!(grid.pending(cx), 0);
    });
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("written".to_string())
    );
}

#[gpui_kit::test]
fn undoing_a_discard_restores_the_edits(cx: &mut TestAppContext) {
    let (_database, handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "kept after all");
    focus_grid(cx, &view);
    press(cx, handle, "secondary-alt-z");
    cx.run_until_parked();
    press(cx, handle, "secondary-z");
    cx.run_until_parked();

    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    grid.read_with(cx, |grid, cx| {
        assert_eq!(grid.cell_for_test(0, 1, cx), Some("kept after all".into()));
    });
}

#[gpui_kit::test]
fn undo_drops_a_write_waiting_on_its_question(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view_with_safety(cx, SafetyMode::ConfirmWrites);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "unconfirmed");
    focus_grid(cx, &view);
    press(cx, handle, "secondary-s");
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.confirming_for_test().is_some()));

    press(cx, handle, "secondary-z");
    cx.run_until_parked();
    assert!(
        !view.read_with(cx, |view, _| view.confirming_for_test().is_some()),
        "the question was about edits undo took back"
    );
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string())
    );
}

#[gpui_kit::test]
fn the_sql_preview_shows_the_staged_statements_without_running_them(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view_with_safety(cx, SafetyMode::Staged);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "it's new");
    focus_grid(cx, &view);
    cx.run_until_parked();
    click_in_session(cx, handle, "preview-sql");
    cx.run_until_parked();

    let preview = view
        .read_with(cx, |view, _| view.sql_preview_for_test())
        .expect("the preview should be open");
    assert!(
        preview.starts_with("update items set name = ? where id = ?;"),
        "the preview should show the statement as it is sent: {preview}"
    );
    assert!(
        preview.contains("-- values: 'it''s new', '1'"),
        "the preview should list the bound values in order: {preview}"
    );
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string()),
        "showing the SQL must not write"
    );

    // Marking a row for deletion shows up in the open preview, after the
    // update, which is the order Apply runs them in.
    pick_row(cx, handle, 1);
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    grid.update(cx, |grid, cx| grid.delete_selected(cx));
    cx.run_until_parked();
    let preview = view
        .read_with(cx, |view, _| view.sql_preview_for_test())
        .expect("the preview should still be open");
    let update = preview.find("update").expect("the update should be shown");
    let delete = preview
        .find("delete from items where id = ?;")
        .unwrap_or_else(|| panic!("the delete should be shown: {preview}"));
    assert!(
        update < delete,
        "statements should be in run order: {preview}"
    );

    // Once nothing is staged, the preview closes on its own.
    view.update(cx, |view, cx| view.discard_for_test(cx));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.sql_preview_for_test()),
        None
    );
}

#[gpui_kit::test]
fn a_confirming_connection_still_asks_after_the_preview(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view_with_safety(cx, SafetyMode::ConfirmWrites);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "previewed");
    focus_grid(cx, &view);
    press(cx, handle, "secondary-alt-p");
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |view, _| view.sql_preview_for_test())
            .is_some_and(|preview| preview.contains("'previewed'")),
        "the shortcut should open the preview"
    );

    // Applying from here still goes through the question.
    view.update(cx, |view, cx| view.commit(cx));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.confirming_for_test()),
        Some("1 edited row".to_string())
    );
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string()),
        "nothing should have been sent before the answer"
    );
    click_in_session(cx, handle, "confirm-write");
    cx.run_until_parked();
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("previewed".to_string())
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.sql_preview_for_test()),
        None,
        "with nothing left to write the preview closes"
    );
}

/// A cell still being typed into is in the open preview, as Apply would
/// fold it in, without being finished by the preview.
#[gpui_kit::test]
fn the_sql_preview_includes_the_cell_being_typed(cx: &mut TestAppContext) {
    let (_database, handle, view) = table_view_with_safety(cx, SafetyMode::Staged);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "first");
    focus_grid(cx, &view);
    cx.run_until_parked();
    click_in_session(cx, handle, "preview-sql");
    cx.run_until_parked();

    // Typed over again, the editor left open.
    stage_cell(cx, &view, 0, 1, "second");
    let preview = view
        .read_with(cx, |view, _| view.sql_preview_for_test())
        .expect("the preview should still be open");
    assert!(preview.contains("'second'"), "{preview}");
    assert!(!preview.contains("'first'"), "{preview}");
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    assert!(
        grid.read_with(cx, |grid, cx| grid.staged(cx))[0].cells[0].1 == Some("first".into()),
        "drawing the preview must not finish the edit"
    );
}
