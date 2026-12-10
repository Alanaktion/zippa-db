//! The Import CSV dialog.
//!
//! The runner is covered against a real database in `db::tests::csv_import`;
//! these tests are about the dialog: what it maps and infers on its own,
//! what it blocks, and what the session does when a run finishes.

use super::*;

use crate::db::import::mapping::Source;
use crate::db::{DatabaseObject, ObjectKind, OnError};
use crate::ui::csv_import::CsvImportView;

fn items() -> DatabaseObject {
    DatabaseObject {
        schema: None,
        name: "items".into(),
        kind: ObjectKind::Table,
    }
}

/// Open the dialog on `path`, aimed at `target`, the way the sidebar's
/// "Import CSV…" does once the file is picked.
fn open_csv(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    session: &Entity<Session>,
    path: std::path::PathBuf,
    target: Option<DatabaseObject>,
) -> Entity<CsvImportView> {
    let session_for_open = session.clone();
    cx.update_window(handle.window.into(), |_, window, cx| {
        session_for_open.update(cx, |session, cx| {
            session.open_csv_import(path, target, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    session
        .read_with(cx, |session, _| session.csv_import_view_for_test())
        .expect("the CSV import dialog should be open")
}

fn start(cx: &mut TestAppContext, view: &Entity<CsvImportView>, check: bool) {
    view.update(cx, |view, cx| view.start_for_test(check, cx));
    cx.run_until_parked();
}

fn count(database: &TempDatabase, table: &str) -> i64 {
    runtime::block_on(async {
        let connection = Connection::open(database.config(), None)
            .await
            .expect("could not reopen the test database");
        let result = connection
            .run_query(&format!("SELECT count(*) FROM {table}"))
            .await;
        connection.close().await;
        match result {
            Ok(result) => result.rows[0][0]
                .as_ref()
                .expect("count(*) is never null")
                .parse()
                .expect("count(*) is a number"),
            Err(_) => 0,
        }
    })
}

#[gpui_kit::test]
fn a_file_is_mapped_onto_the_table_by_its_headers(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    // Out of order, a different case, and a column the table lacks.
    let path = dir.file("items.csv", "Name,ID,extra\ngamma,3,x\ndelta,4,y\n");
    let (database, handle, session) = workspace_session(cx);

    let view = open_csv(cx, &handle, &session, path, Some(items()));
    view.read_with(cx, |view, cx| {
        assert!(!view.is_new_table_for_test());
        let plan = view.plan_for_test(cx).expect("the dialog has a plan");
        let sources: Vec<(String, Source)> = plan
            .columns
            .iter()
            .map(|(column, source)| (column.name.clone(), source.clone()))
            .collect();
        assert_eq!(
            sources,
            [
                ("id".to_string(), Source::Field(1)),
                ("name".to_string(), Source::Field(0)),
                ("score".to_string(), Source::Skip),
                ("payload".to_string(), Source::Skip),
            ]
        );
        assert_eq!(view.blocked_reason_for_test(cx), None);
    });

    start(cx, &view, false);
    view.read_with(cx, |view, _| {
        assert!(view.is_done_for_test());
        let summary = view.summary_for_test().expect("a summary");
        assert_eq!(summary.rows_written, 2);
    });
    assert_eq!(count(&database, "items"), 4);
}

#[gpui_kit::test]
fn a_check_reports_and_writes_nothing(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    let path = dir.file("items.csv", "id,name\n3,gamma\n1,taken\n");
    let (database, handle, session) = workspace_session(cx);

    let view = open_csv(cx, &handle, &session, path, Some(items()));
    start(cx, &view, true);
    view.read_with(cx, |view, _| {
        // Back on the form, with the findings in place.
        assert!(view.is_ready_for_test());
        let summary = view.summary_for_test().expect("a check summary");
        assert!(summary.checked);
        assert_eq!(summary.errors.len(), 1);
        assert_eq!(summary.errors[0].line, 3);
    });
    assert_eq!(count(&database, "items"), 2);
}

#[gpui_kit::test]
fn a_new_table_is_inferred_created_and_listed(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    let path = dir.file(
        "Sales 2024.csv",
        "region\tunits\tprice\tsold_on\nnorth\t3\t9.50\t2024-01-02\nsouth\t12\t10\t2024-02-03\n",
    );
    let (database, handle, session) = workspace_session(cx);

    // No target: a new table, named from the file.
    let view = open_csv(cx, &handle, &session, path, None);
    view.read_with(cx, |view, cx| {
        assert!(view.is_new_table_for_test());
        assert_eq!(view.new_type_for_test(1, cx).as_deref(), Some("INTEGER"));
        assert_eq!(view.new_type_for_test(2, cx).as_deref(), Some("NUMERIC"));
        assert_eq!(view.new_type_for_test(3, cx).as_deref(), Some("DATE"));
        let plan = view.plan_for_test(cx).expect("a plan");
        assert_eq!(plan.table.name, "sales_2024");
        assert_eq!(plan.csv.delimiter, b'\t');
    });

    // Leave the price out and key the table on the region.
    view.update(cx, |view, cx| {
        view.set_new_column_for_test(2, false, false, cx);
        view.set_new_column_for_test(0, true, true, cx);
    });
    start(cx, &view, false);
    view.read_with(cx, |view, _| {
        let summary = view.summary_for_test().expect("a summary");
        assert_eq!(summary.rows_written, 2, "{:?}", view.failure_for_test());
    });
    assert_eq!(count(&database, "sales_2024"), 2);

    cx.run_until_parked();
    let labels = session.read_with(cx, |session, _| session.visible_object_labels());
    assert!(labels.contains(&"sales_2024".to_string()), "{labels:?}");
}

#[gpui_kit::test]
fn a_new_table_cannot_take_a_name_in_use(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    let path = dir.file("items.csv", "a,b\n1,2\n");
    let (_database, handle, session) = workspace_session(cx);

    let view = open_csv(cx, &handle, &session, path, None);
    view.read_with(cx, |view, cx| {
        let reason = view.blocked_reason_for_test(cx).expect("blocked");
        assert!(reason.contains("already exists"), "{reason}");
    });
}

#[gpui_kit::test]
fn leaving_out_a_required_column_or_emptying_unconfirmed_blocks(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    let path = dir.file("items.csv", "id,name\n3,gamma\n");
    let (database, handle, session) = workspace_session(cx);

    let view = open_csv(cx, &handle, &session, path, Some(items()));
    view.update(cx, |view, cx| {
        view.set_empty_first_for_test(true, false, cx)
    });
    view.read_with(cx, |view, cx| {
        let reason = view.blocked_reason_for_test(cx).expect("blocked");
        assert!(reason.contains("confirm"), "{reason}");
    });
    start(cx, &view, false);
    assert_eq!(
        count(&database, "items"),
        2,
        "a blocked import must not run"
    );

    // Confirmed, it empties the table inside the run.
    view.update(cx, |view, cx| {
        view.set_empty_first_for_test(true, true, cx);
        view.set_on_error_for_test(OnError::Rollback, cx);
    });
    start(cx, &view, false);
    assert_eq!(count(&database, "items"), 1);
}

#[gpui_kit::test]
fn picking_a_table_asks_again_before_emptying_it(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    let path = dir.file("items.csv", "id,name\n3,gamma\n");
    let (database, handle, session) = workspace_session(cx);

    let view = open_csv(cx, &handle, &session, path, Some(items()));
    view.update(cx, |view, cx| view.set_empty_first_for_test(true, true, cx));
    // A delete confirmed for one table is not one for the next picked.
    cx.update_window(handle.window.into(), |_, window, cx| {
        view.update(cx, |view, cx| view.pick_table_for_test(0, window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        let plan = view.plan_for_test(cx).expect("a plan");
        assert!(!plan.empty_first, "picking a table clears the delete");
    });
    start(cx, &view, false);
    assert_eq!(count(&database, "items"), 3, "nothing was deleted");
}

#[gpui_kit::test]
fn a_read_only_connection_blocks_the_csv_import(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    let path = dir.file("items.csv", "id,name\n3,gamma\n");
    let (_database, handle, session) = workspace_session_with_safety(cx, SafetyMode::ReadOnly);

    let view = open_csv(cx, &handle, &session, path, Some(items()));
    view.read_with(cx, |view, cx| {
        let reason = view.blocked_reason_for_test(cx).expect("blocked");
        assert!(reason.contains("read-only"), "{reason}");
    });
    start(cx, &view, false);
    view.read_with(cx, |view, _| assert!(view.is_ready_for_test()));
}

#[gpui_kit::test]
fn a_headerless_file_maps_by_position(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    let path = dir.file("items.csv", "gamma,2.5\ndelta,3\n");
    let (_database, handle, session) = workspace_session(cx);

    let view = open_csv(cx, &handle, &session, path, Some(items()));
    view.read_with(cx, |view, cx| {
        let plan = view.plan_for_test(cx).expect("a plan");
        assert!(
            !plan.csv.has_header,
            "the sniffer sees data in the first row"
        );
        // The rowid key is skipped, so the fields land on name and score.
        let sources: Vec<Source> = plan
            .columns
            .iter()
            .map(|(_, source)| source.clone())
            .collect();
        assert_eq!(
            sources,
            [
                Source::Skip,
                Source::Field(0),
                Source::Field(1),
                Source::Skip
            ]
        );
    });
}

#[gpui_kit::test]
fn escape_closes_the_csv_dialog(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    let path = dir.file("items.csv", "id\n1\n");
    let (_database, handle, session) = workspace_session(cx);
    open_csv(cx, &handle, &session, path, Some(items()));

    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(
        session
            .read_with(cx, |session, _| session.csv_import_view_for_test())
            .is_none()
    );
    assert!(!workspace_dialog_open(cx, &handle));
}

#[gpui_kit::test]
fn updating_existing_rows_needs_the_key_mapped(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    let path = dir.file("items.csv", "id,name\n1,renamed\n");
    let (database, handle, session) = workspace_session(cx);

    let view = open_csv(cx, &handle, &session, path, Some(items()));
    view.update(cx, |view, cx| {
        view.set_on_conflict_for_test(crate::db::import::mapping::OnConflict::Update, cx)
    });
    // Leave the key out: there is nothing to match existing rows on.
    cx.update_window(handle.window.into(), |_, window, cx| {
        view.update(cx, |view, cx| view.set_source_for_test(0, 0, window, cx));
    })
    .unwrap();
    view.read_with(cx, |view, cx| {
        let reason = view.blocked_reason_for_test(cx).expect("blocked");
        assert!(reason.contains("primary key"), "{reason}");
    });

    // Map it back to the file's id field, and the row is updated in place.
    cx.update_window(handle.window.into(), |_, window, cx| {
        view.update(cx, |view, cx| view.set_source_for_test(0, 2, window, cx));
    })
    .unwrap();
    start(cx, &view, false);
    assert_eq!(count(&database, "items"), 2);
    let name = runtime::block_on(async {
        let connection = Connection::open(database.config(), None)
            .await
            .expect("reopen");
        let result = connection
            .run_query("SELECT name FROM items WHERE id = 1")
            .await
            .expect("read");
        connection.close().await;
        result.rows[0][0].clone()
    });
    assert_eq!(name.as_deref(), Some("renamed"));
}
