//! The structure tab: editing columns, indexes, and foreign keys, and the
//! statements (or SQLite rebuild) each change generates.

use super::*;
use crate::db::{ReferentialAction, SafetyMode};
use crate::ui::session::tab::ObjectViewMode;
use gpui_kit::ScrollDelta;
use gpui_kit::assets::IconName;

/// One value out of the test database, read through a second connection so it
/// is the server's answer rather than the view's.
fn value(database: &TempDatabase, sql: &str) -> Option<String> {
    runtime::block_on(async {
        let connection = Connection::open(database.config(), None)
            .await
            .expect("could not reopen the test database");
        let result = connection
            .run_query(sql)
            .await
            .expect("the verification query failed");
        connection.close().await;
        result
            .rows
            .first()
            .and_then(|row| row.first().cloned())
            .flatten()
    })
}

#[gpui_kit::test]
fn opening_a_tables_structure_shows_its_columns(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);

    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have loaded");

    let names: Vec<&str> = schema
        .columns
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(names, ["id", "name", "score", "payload"]);
    assert!(
        schema.columns[0].is_primary_key,
        "id is the table's primary key"
    );
    assert!(!schema.columns[1].is_primary_key);
    assert!(schema.indexes.is_empty());
    assert!(schema.foreign_keys.is_empty());
    assert!(
        view.read_with(cx, |view, _| view.error_for_test())
            .is_none()
    );
}

#[gpui_kit::test]
fn the_structure_tab_is_named_after_its_table(cx: &mut TestAppContext) {
    let (_database, handle, _view) = schema_view(cx);

    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.tab_titles(cx))
            .unwrap(),
        ["Query 1", "items"],
        "a structure tab takes the table's name, with no suffix"
    );
    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.tab_icons(cx))
            .unwrap(),
        [IconName::SquareTerminal, IconName::ListTree],
        "the icon is what tells a structure tab from a data one"
    );
}

#[gpui_kit::test]
fn a_structure_tab_already_open_is_brought_forward(cx: &mut TestAppContext) {
    let (_database, handle, _view) = schema_view(cx);

    let object = DatabaseObject {
        schema: None,
        name: "items".into(),
        kind: ObjectKind::Table,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.tab_titles(cx))
            .unwrap(),
        ["Query 1", "items"],
        "opening the same table's structure again should not duplicate the tab"
    );
}

#[gpui_kit::test]
fn renaming_a_column_previews_and_applies_a_rename_column_statement(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_column_name_for_test(1, "full_name", window, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert_eq!(
        view.read_with(cx, |view, _| view.pending_statements_for_test()),
        Some(vec![
            "ALTER TABLE items RENAME COLUMN name TO full_name".to_string()
        ])
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test()),
        Some("Changes applied".to_string())
    );
    let names = view.read_with(cx, |view, cx| view.column_names_for_test(cx));
    assert_eq!(names, ["id", "full_name", "score", "payload"]);

    // The rename really ran on the server, not just in the form.
    assert_eq!(
        runtime::block_on(async {
            let connection = Connection::open(database.config(), None)
                .await
                .expect("could not reopen the test database");
            let result = connection
                .run_query("select full_name from items where id = 1")
                .await
                .expect("the renamed column should be queryable");
            connection.close().await;
            result.rows[0][0].clone()
        }),
        Some("alpha".to_string())
    );
}

#[gpui_kit::test]
fn dropping_a_column_previews_and_applies_a_drop_column_statement(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.toggle_drop_for_test(2, cx))
        .unwrap();

    view.downgrade()
        .update_in(cx, |view, window, cx| view.preview_for_test(window, cx))
        .unwrap();
    assert_eq!(
        view.read_with(cx, |view, _| view.pending_statements_for_test()),
        Some(vec!["ALTER TABLE items DROP COLUMN score".to_string()])
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    let names = view.read_with(cx, |view, cx| view.column_names_for_test(cx));
    assert_eq!(names, ["id", "name", "payload"]);
}

#[gpui_kit::test]
fn adding_a_column_previews_and_applies_an_add_column_statement(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.add_column_for_test(window, cx);
            let index = view.column_names_for_test(cx).len() - 1;
            view.set_column_name_for_test(index, "note", window, cx);
            view.set_column_nullable_for_test(index, true, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    let statements = view
        .read_with(cx, |view, _| view.pending_statements_for_test())
        .expect("adding a named column should generate a statement");
    assert_eq!(statements.len(), 1);
    assert!(statements[0].starts_with("ALTER TABLE items ADD COLUMN note "));

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    let names = view.read_with(cx, |view, cx| view.column_names_for_test(cx));
    assert_eq!(names, ["id", "name", "score", "payload", "note"]);
}

#[gpui_kit::test]
fn retyping_a_column_on_sqlite_rebuilds_the_table(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_column_type_for_test(2, "TEXT", window, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert!(
        view.read_with(cx, |view, _| view.pending_is_rebuild_for_test()),
        "a retype should be staged as a table rebuild"
    );
    let statements = view
        .read_with(cx, |view, _| view.pending_statements_for_test())
        .expect("a retype should generate statements");
    assert!(statements[0].contains("CREATE TABLE new_items"));
    assert!(statements[0].contains("score TEXT"));
    assert!(statements.iter().any(|s| s == "DROP TABLE items"));
    assert!(
        statements
            .iter()
            .any(|s| s == "ALTER TABLE new_items RENAME TO items")
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test()),
        Some("Changes applied".to_string())
    );
    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have reloaded");
    let score = schema
        .columns
        .iter()
        .find(|column| column.name == "score")
        .expect("score should still be there");
    assert_eq!(score.type_name, "TEXT");

    // The rows moved with the table, and `id INTEGER PRIMARY KEY` is still
    // the rowid alias it was.
    assert_eq!(
        value(&database, "select score from items where id = 1"),
        Some("1.5".to_string())
    );
    assert_eq!(
        value(&database, "select score from items where id = 2"),
        None
    );
    assert_eq!(
        value(&database, "select rowid from items where id = 1"),
        Some("1".to_string())
    );
}

#[gpui_kit::test]
fn changing_a_columns_default_on_sqlite_rebuilds_the_table(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_column_default_for_test(2, "0", window, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert!(view.read_with(cx, |view, _| view.pending_is_rebuild_for_test()));

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test()),
        Some("Changes applied".to_string())
    );
    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have reloaded");
    let score = schema
        .columns
        .iter()
        .find(|column| column.name == "score")
        .expect("score should still be there");
    assert_eq!(score.default.as_deref(), Some("0"));
}

#[gpui_kit::test]
fn previewing_with_nothing_changed_says_so(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| view.preview_for_test(window, cx))
        .unwrap();

    assert_eq!(
        view.read_with(cx, |view, _| view.error_for_test()),
        Some("nothing has changed".to_string())
    );
    assert!(
        view.read_with(cx, |view, _| view.pending_statements_for_test())
            .is_none()
    );
}

#[gpui_kit::test]
fn a_read_only_connection_cannot_edit_columns(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_safety(cx, SafetyMode::ReadOnly);
    let object = DatabaseObject {
        schema: None,
        name: "items".into(),
        kind: ObjectKind::Table,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening a table's structure should open a schema view");

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_column_name_for_test(1, "full_name", window, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    // `preview` refuses outright on a read-only connection, so there is
    // nothing waiting to be applied.
    assert!(
        view.read_with(cx, |view, _| view.pending_statements_for_test())
            .is_none()
    );
}

#[gpui_kit::test]
fn adding_an_index_previews_and_applies_a_create_index_statement(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.add_index_for_test(window, cx);
            view.set_index_name_for_test(0, "items_name_idx", window, cx);
            view.toggle_index_column_for_test(0, "name", true, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert_eq!(
        view.read_with(cx, |view, cx| view.index_names_for_test(cx)),
        ["items_name_idx"]
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.pending_statements_for_test()),
        Some(vec![
            "CREATE INDEX items_name_idx ON items (name)".to_string()
        ])
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have reloaded");
    let index = schema
        .indexes
        .iter()
        .find(|index| index.name == "items_name_idx")
        .expect("the new index should be listed after reload");
    assert_eq!(index.columns, ["name"]);
    assert!(!index.unique);
}

#[gpui_kit::test]
fn dropping_an_index_previews_and_applies_a_drop_index_statement(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();
    run_external(&database, "CREATE INDEX items_name_idx ON items(name)");

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.reload_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.toggle_index_drop_for_test(0, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();
    assert_eq!(
        view.read_with(cx, |view, _| view.pending_statements_for_test()),
        Some(vec!["DROP INDEX items_name_idx".to_string()])
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have reloaded");
    assert!(
        schema
            .indexes
            .iter()
            .all(|index| index.name != "items_name_idx")
    );
}

#[gpui_kit::test]
fn adding_a_composite_unique_index_keeps_the_picked_column_order(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.add_index_for_test(window, cx);
            view.set_index_name_for_test(0, "items_score_name_key", window, cx);
            // Picked out of column order on purpose: the index has to keep
            // the order picked, not the table's own column order.
            view.toggle_index_column_for_test(0, "score", true, cx);
            view.toggle_index_column_for_test(0, "name", true, cx);
            view.set_index_unique_for_test(0, true, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert_eq!(
        view.read_with(cx, |view, _| view.pending_statements_for_test()),
        Some(vec![
            "CREATE UNIQUE INDEX items_score_name_key ON items (score, name)".to_string()
        ])
    );
}

#[gpui_kit::test]
fn adding_a_primary_key_index_on_sqlite_rebuilds_the_table(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.add_index_for_test(window, cx);
            view.set_index_name_for_test(0, "items_score_pkey", window, cx);
            view.toggle_index_column_for_test(0, "score", true, cx);
            view.set_index_primary_key_for_test(0, true, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert!(view.read_with(cx, |view, _| view.pending_is_rebuild_for_test()));
    let statements = view
        .read_with(cx, |view, _| view.pending_statements_for_test())
        .expect("a primary key change should generate a rebuild");
    assert!(statements[0].contains("PRIMARY KEY (score)"));

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test()),
        Some("Changes applied".to_string())
    );
    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have reloaded");
    let score = schema
        .columns
        .iter()
        .find(|column| column.name == "score")
        .expect("score should still be there");
    assert!(
        score.is_primary_key,
        "the new primary key should be in the reloaded structure"
    );
}

#[gpui_kit::test]
fn the_referenced_table_picker_lists_other_tables_but_not_this_one(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();
    run_external(
        &database,
        "CREATE TABLE tags (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.reload_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    let tables = view.read_with(cx, |view, _| view.tables_for_test());
    let names: Vec<&str> = tables.iter().map(|table| table.name.as_str()).collect();
    assert_eq!(
        names,
        ["tags"],
        "the table being inspected should not list itself"
    );
}

#[gpui_kit::test]
fn picking_a_referenced_table_reads_its_columns(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();
    run_external(
        &database,
        "CREATE TABLE tags (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.reload_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    let tags = view
        .read_with(cx, |view, _| view.tables_for_test())
        .into_iter()
        .find(|table| table.name == "tags")
        .expect("tags should be offered as a referenced table");

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.push_new_foreign_key_row_for_test(window, cx);
            view.pick_referenced_table_for_test(0, tags, cx);
        })
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.referenced_table_columns_for_test(0)),
        ["id", "label"]
    );
}

#[gpui_kit::test]
fn adding_a_foreign_key_on_sqlite_rebuilds_the_table(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();
    // A referenced value that matches `items.name`, so the check the rebuild
    // runs before committing passes.
    run_external(
        &database,
        "CREATE TABLE tags (label TEXT PRIMARY KEY, note TEXT)",
    );
    run_external(&database, "INSERT INTO tags VALUES ('alpha', 'first')");

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.reload_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    let tags = view
        .read_with(cx, |view, _| view.tables_for_test())
        .into_iter()
        .find(|table| table.name == "tags")
        .expect("tags should be offered as a referenced table");

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.add_foreign_key_for_test(window, cx);
            view.set_foreign_key_name_for_test(0, "items_name_fkey", window, cx);
            view.toggle_foreign_key_column_for_test(0, "name", true, cx);
            view.pick_referenced_table_for_test(0, tags, cx);
        })
        .unwrap();
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.toggle_referenced_column_for_test(0, "label", true, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert!(view.read_with(cx, |view, _| view.pending_is_rebuild_for_test()));
    let statements = view
        .read_with(cx, |view, _| view.pending_statements_for_test())
        .expect("adding a foreign key should generate a rebuild");
    assert!(statements[0].contains("FOREIGN KEY (name) REFERENCES tags (label)"));

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test()),
        Some("Changes applied".to_string())
    );
    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have reloaded");
    assert_eq!(schema.foreign_keys.len(), 1);
    assert_eq!(schema.foreign_keys[0].columns, ["name"]);
    assert_eq!(schema.foreign_keys[0].referenced_table, "tags");
}

#[gpui_kit::test]
fn a_rebuild_that_breaks_a_foreign_key_is_rolled_back(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();
    // A parent with no matching row for `items.name = 'alpha'`.
    run_external(&database, "CREATE TABLE tags (label TEXT PRIMARY KEY)");

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.reload_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    let tags = view
        .read_with(cx, |view, _| view.tables_for_test())
        .into_iter()
        .find(|table| table.name == "tags")
        .expect("tags should be offered as a referenced table");

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.add_foreign_key_for_test(window, cx);
            view.set_foreign_key_name_for_test(0, "items_name_fkey", window, cx);
            view.toggle_foreign_key_column_for_test(0, "name", true, cx);
            view.pick_referenced_table_for_test(0, tags, cx);
        })
        .unwrap();
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.toggle_referenced_column_for_test(0, "label", true, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    let error = view
        .read_with(cx, |view, _| view.error_for_test())
        .expect("a broken relationship should fail the rebuild");
    assert!(error.contains("foreign key"), "unexpected error: {error}");

    // The table is untouched, so it still has no foreign key.
    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have reloaded");
    assert!(schema.foreign_keys.is_empty());
    assert_eq!(
        value(&database, "select count(*) from items"),
        Some("2".to_string())
    );
}

#[gpui_kit::test]
fn the_on_delete_and_on_update_actions_can_be_set_on_a_new_row(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.push_new_foreign_key_row_for_test(window, cx);
            view.set_foreign_key_on_delete_for_test(0, ReferentialAction::Cascade, cx);
            view.set_foreign_key_on_update_for_test(0, ReferentialAction::SetNull, cx);
        })
        .unwrap();

    assert_eq!(
        view.read_with(cx, |view, _| view.foreign_key_actions_for_test(0)),
        (ReferentialAction::Cascade, ReferentialAction::SetNull)
    );
}

#[gpui_kit::test]
fn dropping_an_existing_foreign_key_on_sqlite_rebuilds_the_table(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);
    run_external(
        &database,
        "CREATE TABLE tagged_items (item_id INTEGER, FOREIGN KEY(item_id) REFERENCES items(id))",
    );

    let object = DatabaseObject {
        schema: None,
        name: "tagged_items".into(),
        kind: ObjectKind::Table,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening a table's structure should open a schema view");

    assert_eq!(
        view.read_with(cx, |view, _| view.schema_for_test())
            .expect("the structure should have loaded")
            .foreign_keys
            .len(),
        1
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| {
            view.toggle_foreign_key_drop_for_test(0, cx)
        })
        .unwrap();
    view.downgrade()
        .update_in(cx, |view, window, cx| view.preview_for_test(window, cx))
        .unwrap();

    assert!(view.read_with(cx, |view, _| view.pending_is_rebuild_for_test()));

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test()),
        Some("Changes applied".to_string())
    );
    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have reloaded");
    assert!(schema.foreign_keys.is_empty());
}

#[gpui_kit::test]
fn foreign_keys_can_be_added_on_sqlite(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.add_foreign_key_for_test(window, cx)
        })
        .unwrap();

    assert_eq!(
        view.read_with(cx, |view, cx| view.foreign_key_names_for_test(cx))
            .len(),
        1,
        "the add affordance should stage a new foreign key row on SQLite"
    );
}

#[gpui_kit::test]
fn a_tables_data_and_structure_are_different_tabs(cx: &mut TestAppContext) {
    let (_database, handle, _view) = schema_view(cx);

    let object = DatabaseObject {
        schema: None,
        name: "items".into(),
        kind: ObjectKind::Table,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_object(&object, ObjectViewMode::Data, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.tab_titles(cx))
            .unwrap(),
        ["Query 1", "items", "items"],
        "the data tab and the structure tab share a title"
    );
    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.tab_icons(cx))
            .unwrap(),
        [
            IconName::SquareTerminal,
            IconName::ListTree,
            IconName::Table
        ],
        "so the icon is what tells them apart"
    );
}

/// A structure taller than the pane has to scroll: the foreign keys at the
/// bottom must not be stranded below the fold with no way to reach them.
#[gpui_kit::test]
fn a_long_structure_scrolls_down_to_its_foreign_keys(cx: &mut TestAppContext) {
    let (_database, handle, view) = schema_view(cx);

    // Pad the index list until the page is taller than the 600px window.
    view.downgrade()
        .update_in(cx, |view, window, cx| {
            for _ in 0..24 {
                view.add_index_for_test(window, cx);
            }
        })
        .unwrap();

    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);

        let keys = window.find("foreign-keys-section");
        assert!(
            !keys.visible(),
            "the foreign keys should start below the fold: {:?}",
            keys.bounds()
        );

        // A negative y delta scrolls the page down, as a wheel over it would.
        window.scroll(
            "schema-view",
            ScrollDelta::Pixels(point(px(0.), px(-4000.))),
            cx,
        );
        window.render_frame(cx);

        let keys = window.find("foreign-keys-section");
        assert!(
            keys.visible(),
            "scrolling down should bring the foreign keys into view: {:?}",
            keys.bounds()
        );
        // The foreign-key table is wider than the pane, so its overflow must
        // live in the per-table scroll region rather than stretching the
        // section past the window, where it would be clipped with no way back.
        assert!(
            keys.bounds().right() <= px(WINDOW.0),
            "the foreign keys should be contained by the pane: {:?}",
            keys.bounds()
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_rebuild_puts_the_indexes_triggers_and_views_back(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();
    run_external(&database, "CREATE INDEX items_name_idx ON items(name)");
    run_external(
        &database,
        "CREATE TRIGGER items_noop AFTER DELETE ON items BEGIN SELECT 1; END",
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.reload_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_column_type_for_test(2, "TEXT", window, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test()),
        Some("Changes applied".to_string())
    );

    // The index, the trigger, and the view all came back on the new table.
    assert_eq!(
        value(
            &database,
            "select count(*) from sqlite_master where type = 'index' and name = 'items_name_idx'"
        ),
        Some("1".to_string())
    );
    assert_eq!(
        value(
            &database,
            "select count(*) from sqlite_master where type = 'trigger' and name = 'items_noop'"
        ),
        Some("1".to_string())
    );
    assert_eq!(
        value(
            &database,
            "select count(*) from sqlite_master where type = 'view' and name = 'named_items'"
        ),
        Some("1".to_string())
    );

    // The index really points at the rebuilt table's column.
    assert_eq!(
        value(
            &database,
            "select count(*) from items indexed by items_name_idx"
        ),
        Some("2".to_string())
    );
}

#[gpui_kit::test]
fn a_rebuild_can_rename_and_retype_in_one_go(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_column_name_for_test(1, "full_name", window, cx);
            view.set_column_type_for_test(2, "TEXT", window, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert!(view.read_with(cx, |view, _| view.pending_is_rebuild_for_test()));

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, cx| view.column_names_for_test(cx)),
        ["id", "full_name", "score", "payload"]
    );
    assert_eq!(
        value(&database, "select full_name from items where id = 1"),
        Some("alpha".to_string())
    );

    // The view that read the renamed column was recreated reading the new
    // name, so it still answers.
    assert_eq!(
        value(
            &database,
            "select count(*) from named_items where full_name is not null"
        ),
        Some("1".to_string())
    );
}

#[gpui_kit::test]
fn a_custom_column_type_is_kept_verbatim_in_the_sqlite_rebuild(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.enter_custom_type_for_test(2, cx);
            view.set_column_custom_type_for_test(2, "citext", window, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert!(view.read_with(cx, |view, _| view.pending_is_rebuild_for_test()));
    let statements = view
        .read_with(cx, |view, _| view.pending_statements_for_test())
        .expect("a preview should be pending");
    assert!(
        statements
            .iter()
            .any(|statement| statement.contains("citext")),
        "statements were: {statements:?}"
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        value(
            &database,
            "SELECT type FROM pragma_table_info('items') WHERE name = 'score'"
        ),
        Some("citext".to_string())
    );
}

#[gpui_kit::test]
fn a_column_loaded_with_an_unlisted_type_starts_in_custom_mode(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);
    run_external(
        &database,
        "CREATE TABLE labelled (id INTEGER PRIMARY KEY, tag citext)",
    );

    let object = DatabaseObject {
        schema: None,
        name: "labelled".into(),
        kind: ObjectKind::Table,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening a table's structure should open a schema view");

    assert!(
        view.read_with(cx, |view, _| view.column_type_is_custom_for_test(1)),
        "a citext column is not in the common list, so it should start custom"
    );
    assert_eq!(
        view.read_with(cx, |view, cx| view.column_type_for_test(1, cx)),
        "citext"
    );
    assert!(
        !view.read_with(cx, |view, _| view.column_type_is_custom_for_test(0)),
        "an INTEGER column is in the list, so it should start as the dropdown"
    );
}

#[gpui_kit::test]
fn a_column_with_a_spaced_type_is_not_marked_changed(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    run_external(
        &_database,
        "CREATE TABLE spaced (id INTEGER PRIMARY KEY, x \" text \")",
    );

    let object = DatabaseObject {
        schema: None,
        name: "spaced".into(),
        kind: ObjectKind::Table,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening a table's structure should open a schema view");

    // The snapshot keeps the loaded text verbatim, so the untouched
    // column does not read as retyped.
    assert_eq!(
        view.read_with(cx, |view, cx| view.column_snapshot_type_for_test(1, cx)),
        " text "
    );
    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.preview_for_test(window, cx);
        })
        .unwrap();
    assert!(
        view.read_with(cx, |view, _| view.pending_statements_for_test())
            .is_none(),
        "an untouched column should stage no rebuild"
    );
}

#[gpui_kit::test]
fn a_column_with_a_tab_in_its_type_is_not_marked_changed(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    run_external(
        &_database,
        "CREATE TABLE tabbed (id INTEGER PRIMARY KEY, x \"B\tLOB\")",
    );

    let object = DatabaseObject {
        schema: None,
        name: "tabbed".into(),
        kind: ObjectKind::Table,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening a table's structure should open a schema view");

    // The input deletes the tab on load, but the snapshot keeps the
    // loaded text, so the untouched column does not read as retyped.
    assert_eq!(
        view.read_with(cx, |view, cx| view.column_snapshot_type_for_test(1, cx)),
        "B\tLOB"
    );
    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.preview_for_test(window, cx);
        })
        .unwrap();
    assert!(
        view.read_with(cx, |view, _| view.pending_statements_for_test())
            .is_none(),
        "an untouched column should stage no rebuild"
    );
}

#[gpui_kit::test]
fn a_table_with_a_check_constraint_cannot_be_rebuilt(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);
    run_external(
        &database,
        "CREATE TABLE checked (id INTEGER PRIMARY KEY, n INTEGER CHECK (n > 0))",
    );

    let object = DatabaseObject {
        schema: None,
        name: "checked".into(),
        kind: ObjectKind::Table,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening a table's structure should open a schema view");

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_column_type_for_test(1, "TEXT", window, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    let error = view
        .read_with(cx, |view, _| view.error_for_test())
        .expect("a CHECK constraint should refuse the rebuild");
    assert!(error.contains("CHECK"), "unexpected error: {error}");
    assert!(
        view.read_with(cx, |view, _| view.pending_statements_for_test())
            .is_none()
    );
}

#[gpui_kit::test]
fn making_a_null_column_not_null_is_rolled_back(cx: &mut TestAppContext) {
    let (database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    // `items.name` has a NULL in it, so the NOT NULL copy cannot succeed.
    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_column_nullable_for_test(1, false, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();
    assert!(view.read_with(cx, |view, _| view.pending_is_rebuild_for_test()));

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert!(
        view.read_with(cx, |view, _| view.error_for_test())
            .is_some(),
        "the copy should fail on the NULL"
    );

    // Nothing changed: the column is still nullable and both rows are there.
    assert_eq!(
        value(&database, "select count(*) from items"),
        Some("2".to_string())
    );
    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have reloaded");
    let name = schema
        .columns
        .iter()
        .find(|column| column.name == "name")
        .expect("name should still be there");
    assert!(name.nullable);
}

#[gpui_kit::test]
fn dropping_a_unique_constraint_on_sqlite_rebuilds_the_table(cx: &mut TestAppContext) {
    let (database, handle) = session_with_objects(cx);
    run_external(
        &database,
        "CREATE TABLE unique_items (id INTEGER, label TEXT UNIQUE)",
    );

    let object = DatabaseObject {
        schema: None,
        name: "unique_items".into(),
        kind: ObjectKind::Table,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening a table's structure should open a schema view");

    // The `UNIQUE` constraint is the table's one index, an auto-index with no
    // SQL of its own and so no plain `DROP INDEX` to take it off.
    assert_eq!(
        view.read_with(cx, |view, _| view.schema_for_test())
            .expect("the structure should have loaded")
            .indexes
            .len(),
        1
    );

    view.downgrade()
        .update_in(cx, |view, _window, cx| {
            view.toggle_index_drop_for_test(0, cx)
        })
        .unwrap();
    view.downgrade()
        .update_in(cx, |view, window, cx| view.preview_for_test(window, cx))
        .unwrap();

    assert!(view.read_with(cx, |view, _| view.pending_is_rebuild_for_test()));

    view.downgrade()
        .update_in(cx, |view, _window, cx| view.apply_for_test(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test()),
        Some("Changes applied".to_string())
    );
    let schema = view
        .read_with(cx, |view, _| view.schema_for_test())
        .expect("the structure should have reloaded");
    assert!(schema.indexes.is_empty());

    // The constraint really is gone: a repeated label is now accepted.
    run_external(&database, "INSERT INTO unique_items VALUES (1, 'x')");
    run_external(&database, "INSERT INTO unique_items VALUES (2, 'x')");
    assert_eq!(
        value(&database, "select count(*) from unique_items"),
        Some("2".to_string())
    );
}

#[gpui_kit::test]
fn a_new_table_previews_a_create_table_statement(cx: &mut TestAppContext) {
    let (_database, handle, view) = new_table_view(cx);

    assert!(
        view.read_with(cx, |view, _| view.is_new_table_for_test()),
        "the tab should be in new-table mode"
    );
    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.tab_titles(cx))
            .unwrap(),
        ["Query 1", "New table"],
        "a new-table tab is titled for what it is, not for a table"
    );

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_table_name_for_test("tags", window, cx);
            view.set_column_name_for_test(0, "id", window, cx);
            view.set_column_type_for_test(0, "INTEGER", window, cx);
            view.set_column_nullable_for_test(0, false, cx);
            view.add_column_for_test(window, cx);
            view.set_column_name_for_test(1, "label", window, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert_eq!(
        view.read_with(cx, |view, _| view.pending_statements_for_test()),
        Some(vec![
            "CREATE TABLE tags (id INTEGER NOT NULL, label TEXT)".to_string()
        ])
    );
}

#[gpui_kit::test]
fn a_new_table_inlines_its_primary_key_on_sqlite(cx: &mut TestAppContext) {
    let (_database, _handle, view) = new_table_view(cx);

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_table_name_for_test("tags", window, cx);
            view.set_column_name_for_test(0, "id", window, cx);
            view.set_column_type_for_test(0, "INTEGER", window, cx);
            view.add_index_for_test(window, cx);
            view.set_index_name_for_test(0, "tags_pkey", window, cx);
            view.set_index_primary_key_for_test(0, true, cx);
            // The picker offers the form's own column rows in new-table mode.
            view.toggle_index_column_for_test(0, "id", true, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();

    assert_eq!(
        view.read_with(cx, |view, _| view.pending_statements_for_test()),
        Some(vec![
            "CREATE TABLE tags (id INTEGER, PRIMARY KEY (id))".to_string()
        ])
    );
}

#[gpui_kit::test]
fn a_new_table_without_a_name_or_columns_does_not_preview(cx: &mut TestAppContext) {
    let (_database, _handle, view) = new_table_view(cx);

    // No name yet: the preview says so rather than generating anything.
    view.downgrade()
        .update_in(cx, |view, window, cx| view.preview_for_test(window, cx))
        .unwrap();
    assert_eq!(
        view.read_with(cx, |view, _| view.error_for_test()),
        Some("the table needs a name".to_string())
    );
    assert!(
        view.read_with(cx, |view, _| view.pending_statements_for_test())
            .is_none()
    );

    // A name but no columns: still nothing to create.
    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_table_name_for_test("tags", window, cx);
            view.preview_for_test(window, cx);
        })
        .unwrap();
    assert_eq!(
        view.read_with(cx, |view, _| view.error_for_test()),
        Some("a table needs at least one column".to_string())
    );
}

#[gpui_kit::test]
fn a_new_table_applies_and_becomes_its_structure_tab(cx: &mut TestAppContext) {
    let (database, handle, view) = new_table_view(cx);

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_table_name_for_test("tags", window, cx);
            view.set_column_name_for_test(0, "id", window, cx);
            view.set_column_type_for_test(0, "INTEGER", window, cx);
            view.add_column_for_test(window, cx);
            view.set_column_name_for_test(1, "label", window, cx);
            view.preview_for_test(window, cx);
            view.apply_for_test(cx);
        })
        .unwrap();
    cx.run_until_parked();

    // The CREATE TABLE really ran on the server, not just in the form.
    assert_eq!(
        value(
            &database,
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'tags'"
        ),
        Some("tags".to_string())
    );

    // And the tab is now the new table's ordinary structure tab.
    assert!(
        !view.read_with(cx, |view, _| view.is_new_table_for_test()),
        "applying should leave new-table mode"
    );
    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.tab_titles(cx))
            .unwrap(),
        ["Query 1", "tags"],
        "the tab takes the created table's name"
    );
    assert_eq!(
        view.read_with(cx, |view, cx| view.column_names_for_test(cx)),
        ["id", "label"],
        "the structure is re-read from the server after the create"
    );
}

#[gpui_kit::test]
fn inspecting_a_views_structure_shows_its_create_view_statement(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    let object = DatabaseObject {
        schema: None,
        name: "named_items".into(),
        kind: ObjectKind::View,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening a view's structure should open a schema view");

    let source = view.read_with(cx, |view, cx| view.view_source_for_test(cx));
    assert!(
        source.to_ascii_uppercase().starts_with("CREATE VIEW"),
        "a view's structure should show its CREATE VIEW statement, got: {source}"
    );
    assert!(
        source.contains("named_items"),
        "the statement should name the view, got: {source}"
    );
    assert!(
        view.read_with(cx, |view, _| view.error_for_test())
            .is_none(),
        "the definition should load without an error"
    );
}

#[gpui_kit::test]
fn opening_new_table_twice_brings_the_first_tab_forward(cx: &mut TestAppContext) {
    let (_database, handle, _view) = new_table_view(cx);

    handle
        .update(cx, |session, window, cx| {
            session.open_new_table_for_test(window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.tab_titles(cx))
            .unwrap(),
        ["Query 1", "New table"],
        "a second new-table tab should not open"
    );
}

#[gpui_kit::test]
fn the_new_table_command_opens_a_tab_except_on_a_read_only_connection(cx: &mut TestAppContext) {
    for (safety, expected) in [
        (SafetyMode::Staged, vec!["Query 1", "New table"]),
        (SafetyMode::ReadOnly, vec!["Query 1"]),
    ] {
        let (_database, handle) = session_with_safety(cx, safety);
        handle
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(crate::ui::session::NewTable), cx)
            })
            .unwrap();
        cx.run_until_parked();

        assert_eq!(
            handle
                .update(cx, |session, _, cx| session.tab_titles(cx))
                .unwrap(),
            expected,
            "New Table on a {safety:?} connection"
        );
    }
}

#[gpui_kit::test]
fn the_sql_panel_shows_the_tables_current_definition(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);

    assert_eq!(
        view.read_with(cx, |view, _| view.panel_for_test()),
        crate::ui::schema_view::Panel::Form,
        "a table's structure tab opens on the form"
    );
    view.downgrade()
        .update_in(cx, |view, _, cx| {
            view.set_panel_for_test(crate::ui::schema_view::Panel::Sql, cx);
        })
        .unwrap();

    let definition = view.read_with(cx, |view, cx| view.definition_for_test(cx));
    assert!(
        definition.to_ascii_uppercase().starts_with("CREATE TABLE"),
        "the SQL panel should show the table's CREATE TABLE, got: {definition}"
    );
    assert!(
        definition.contains("items"),
        "the definition should name the table, got: {definition}"
    );
}

#[gpui_kit::test]
fn a_view_tab_opens_on_sql_with_form_disabled(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);

    let object = DatabaseObject {
        schema: None,
        name: "named_items".into(),
        kind: ObjectKind::View,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening a view's structure should open a schema view");
    assert_eq!(
        view.read_with(cx, |view, _| view.panel_for_test()),
        crate::ui::schema_view::Panel::Sql,
        "a view tab opens on SQL"
    );
    assert!(
        view.read_with(cx, |view, _| view.form_disabled_for_test()),
        "a view tab's Form half is disabled"
    );
}

#[gpui_kit::test]
fn editing_a_column_then_viewing_sql_shows_the_unchanged_definition_and_the_note(
    cx: &mut TestAppContext,
) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_column_name_for_test(1, "full_name", window, cx);
            view.set_panel_for_test(crate::ui::schema_view::Panel::Sql, cx);
        })
        .unwrap();

    let definition = view.read_with(cx, |view, cx| view.definition_for_test(cx));
    assert!(
        !definition.contains("full_name"),
        "the SQL panel shows the database definition, not the pending rename, got: {definition}"
    );
    assert_eq!(
        view.read_with(cx, |view, cx| view.sql_panel_note_for_test(cx)),
        Some("Shows the current database definition, not your pending changes.".to_string()),
        "the panel should say it is not showing pending edits"
    );
}

#[gpui_kit::test]
fn copy_from_the_sql_panel_puts_the_definition_on_the_clipboard(cx: &mut TestAppContext) {
    let (_database, _handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, _, cx| {
            view.set_panel_for_test(crate::ui::schema_view::Panel::Sql, cx);
            view.copy_definition_for_test(cx);
        })
        .unwrap();

    let copied = clipboard(cx).unwrap_or_default();
    assert!(
        copied.to_ascii_uppercase().starts_with("CREATE TABLE"),
        "Copy should put the definition on the clipboard, got: {copied}"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.notice_for_test()),
        Some("Copied definition of items".to_string())
    );
}

#[gpui_kit::test]
fn open_in_query_tab_opens_a_tab_holding_the_definition(cx: &mut TestAppContext) {
    let (_database, handle, view) = schema_view(cx);
    cx.run_until_parked();

    view.downgrade()
        .update_in(cx, |view, _, cx| {
            view.set_panel_for_test(crate::ui::schema_view::Panel::Sql, cx);
        })
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.click("open-definition-in-query-tab", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        handle
            .update(cx, |session, _, cx| session.tab_titles(cx))
            .unwrap(),
        ["Query 1", "items", "Query 2"],
        "opening in a query tab adds one"
    );
    let buffer = handle
        .update(cx, |session, _, cx| {
            session
                .active_editor_for_test(cx)
                .expect("the new tab has an editor")
                .read(cx)
                .sql(cx)
        })
        .unwrap();
    assert!(
        buffer.to_ascii_uppercase().starts_with("CREATE TABLE"),
        "the new query tab should hold the definition, got: {buffer}"
    );
}

#[gpui_kit::test]
fn the_structure_tab_lists_checks_and_triggers(cx: &mut TestAppContext) {
    let (database, handle, _view) = schema_view(cx);

    runtime::block_on(async {
        let connection = Connection::open(database.config(), None)
            .await
            .expect("could not reopen the test database");
        for statement in [
            "CREATE TABLE guarded (id INTEGER PRIMARY KEY, score REAL CHECK (score > 0))",
            "CREATE TRIGGER guarded_guard AFTER INSERT ON guarded BEGIN SELECT 1; END",
        ] {
            connection
                .run_query(statement)
                .await
                .expect("could not seed the table");
        }
        connection.close().await;
    });

    let object = DatabaseObject {
        schema: None,
        name: "guarded".into(),
        kind: ObjectKind::Table,
    };
    handle
        .update(cx, |session, window, cx| {
            session.open_schema_for_test(&object, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening the table's structure should open a schema view");
    let extras = view.read_with(cx, |view, _| view.extras_for_test());
    assert_eq!(extras.checks.len(), 1);
    assert_eq!(extras.checks[0].expression, "CHECK (score > 0)");
    assert_eq!(extras.triggers.len(), 1);
    assert_eq!(extras.triggers[0].name, "guarded_guard");
    assert_eq!(extras.triggers[0].timing, "AFTER");
    assert_eq!(extras.triggers[0].events, "INSERT");
}
