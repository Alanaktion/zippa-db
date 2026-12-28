//! Headless UI tests: render the real views in a test window and check the
//! layout facts that are easy to break, such as controls being pushed out of
//! the window or a pane collapsing to zero height.
//!
//! One file per area, with the fixtures they share kept here: a test that
//! opens a session, types into a grid, or drives a dialog reaches for the same
//! few helpers whatever it is about.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::table::ColumnSort;
use gpui_kit::component::{Root, Theme, ThemeMode, WindowExt};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    App, AppContext as _, Bounds, Context, ElementId, Entity, InputEvent as _, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, TestAppContext,
    VisualTestContext, Window, WindowHandle, point, px, size,
};
use uuid::Uuid;

use crate::app::Workspace;
use crate::settings::{self, Appearance, Settings};
use crate::ui::settings_window;
use crate::ui::welcome::WelcomeEvent;
use crate::workspace_state::{PanelState, SessionState, WorkspaceState};

use crate::db::export::Format;
use crate::db::query::QueryResult;
use crate::db::tests::TempDatabase;
use crate::db::{
    Connection, ConnectionConfig, DatabaseObject, Engine, ObjectKind, SafetyMode, SshAuth,
    SshConfig, SslConfig, SslMode, TagColor, TxnState, runtime,
};
use crate::ui::filter_bar::{FilterSpec, Operator};
use crate::ui::session::{CloseScope, Session};
use crate::ui::welcome::Welcome;

mod agents;
mod chart;
mod comments;
mod completion;
mod connection_info;
mod console;
mod create_database;
mod csv_import;
mod dashboards;
mod editing;
mod editor_lines;
mod erd;
mod explain;
mod export;
mod files;
mod filters;
mod headers;
mod history;
mod import;
mod layout;
mod messages;
mod navigation;
mod paging;
mod preferences;
mod process_list;
mod query_digest;
mod quick_switcher;
mod result_edits;
mod row_panel;
mod rows;
mod running;
mod safety;
mod saved_queries;
mod schema;
mod schema_search;
mod server_variables;
mod session;
mod sorting;
mod sqlite_maintenance;
mod table_search;
mod transactions;
mod user_management;
mod value_dialog;
mod variables;
mod welcome;
mod workspace;

const WINDOW: (f32, f32) = (900., 600.);

/// `gpui_kit::component::init` with reduced motion on. GPUI times animations
/// on the wall clock, not the test scheduler's, and a dialog slides into
/// place: in a slow (unoptimized) build it can move between a click's
/// mouse-down and mouse-up, and the click misses its button. Reduced motion
/// draws every one-shot animation at its end state from the first frame.
fn init_ui(cx: &mut App) {
    gpui_kit::component::init(cx);
    cx.set_reduce_motion(true);
}

fn contains(window: Bounds<Pixels>, element: Bounds<Pixels>) -> bool {
    element.left() >= window.left()
        && element.right() <= window.right()
        && element.top() >= window.top()
        && element.bottom() <= window.bottom()
}

fn result_fixture() -> QueryResult {
    QueryResult {
        columns: vec!["id".into(), "name".into()],
        rows: vec![
            vec![Some("1".into()), Some("alpha".into())],
            vec![Some("2".into()), None],
        ],
        ..QueryResult::default()
    }
}

/// Build a session on a temporary SQLite database with the sidebar filled in.
fn session_with_objects(
    cx: &mut TestAppContext,
) -> (TempDatabase, gpui_kit::WindowHandle<Session>) {
    session_with_safety(cx, SafetyMode::default())
}

/// The same, on a connection that handles inline edits the way `safety` says.
fn session_with_safety(
    cx: &mut TestAppContext,
    safety: SafetyMode,
) -> (TempDatabase, gpui_kit::WindowHandle<Session>) {
    let database = runtime::block_on(TempDatabase::new());
    let config = ConnectionConfig {
        safety,
        ..database.config()
    };
    let connection = runtime::block_on(Connection::open(config, None))
        .expect("could not open the test database");

    cx.update(|cx| {
        init_ui(cx);
        crate::keymap::bind(cx);
    });
    let handle = {
        let connection = Arc::new(connection);
        cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), |window, cx| {
            Session::new(connection, window, cx)
        })
    };

    handle
        .update(cx, |session, _, cx| {
            session.set_metadata_for_test(
                vec!["main".to_string()],
                vec![DatabaseObject {
                    schema: None,
                    name: "items".into(),
                    kind: ObjectKind::Table,
                }],
                cx,
            );
        })
        .unwrap();

    (database, handle)
}

/// Open a table tab on the seeded `items` table and hand back its view.
fn table_view(
    cx: &mut TestAppContext,
) -> (
    TempDatabase,
    gpui_kit::WindowHandle<Session>,
    gpui_kit::Entity<crate::ui::table_view::TableView>,
) {
    table_view_with_safety(cx, SafetyMode::default())
}

/// The same, on a connection that handles inline edits the way `safety` says.
fn table_view_with_safety(
    cx: &mut TestAppContext,
    safety: SafetyMode,
) -> (
    TempDatabase,
    gpui_kit::WindowHandle<Session>,
    gpui_kit::Entity<crate::ui::table_view::TableView>,
) {
    let (database, handle) = session_with_safety(cx, safety);

    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.click("object-items", cx);
    })
    .unwrap();

    let view = handle
        .update(cx, |session, _, cx| session.active_table_view(cx))
        .unwrap()
        .expect("clicking a table should open a table view");

    (database, handle, view)
}

/// Open a structure tab on the seeded `items` table and hand back its view.
fn schema_view(
    cx: &mut TestAppContext,
) -> (
    TempDatabase,
    gpui_kit::WindowHandle<Session>,
    gpui_kit::Entity<crate::ui::schema_view::SchemaView>,
) {
    let (database, handle) = session_with_objects(cx);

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

    (database, handle, view)
}

/// Open a new-table structure tab and hand back its view.
fn new_table_view(
    cx: &mut TestAppContext,
) -> (
    TempDatabase,
    gpui_kit::WindowHandle<Session>,
    gpui_kit::Entity<crate::ui::schema_view::SchemaView>,
) {
    let (database, handle) = session_with_objects(cx);

    handle
        .update(cx, |session, window, cx| {
            session.open_new_table_for_test(window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    let view = handle
        .update(cx, |session, _, cx| session.active_schema_view(cx))
        .unwrap()
        .expect("opening a new table should open a schema view");

    (database, handle, view)
}

/// A directory the file dialogs can be pointed at, removed with the test.
struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("zippa-db-files-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("could not create the scratch directory");
        Self { path }
    }

    /// Put a file in the directory and hand back its path.
    fn file(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.path.join(name);
        std::fs::write(&path, contents).expect("could not write the scratch file");
        path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Point this test's config dir at a scratch directory and turn query
/// history on, on disk — it is off under test unless asked for. Hold the
/// directory for as long as the history is needed.
fn record_history(keep: crate::db::history::Keep) -> ScratchDir {
    let scratch = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(scratch.path.clone());
    crate::db::history::configure(crate::db::history::Retention {
        keep,
        ..crate::db::history::Retention::default()
    });
    scratch
}

/// Draw the session and click a button in it by id.
fn click_in_session(cx: &mut TestAppContext, handle: WindowHandle<Session>, id: &'static str) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.click(id, cx);
    })
    .unwrap();
}

/// Draw the session and send it a keystroke; something inside it must already
/// hold focus for the keystroke to reach the Session key context.
fn press(cx: &mut TestAppContext, handle: WindowHandle<Session>, keystroke: &str) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.press(keystroke, cx);
    })
    .unwrap();
}

/// Four rows whose original, ascending, and descending orders all differ.
fn scores() -> QueryResult {
    QueryResult {
        columns: vec!["score".into(), "name".into()],
        rows: vec![
            vec![Some("10".into()), Some("ada".into())],
            vec![Some("9".into()), Some("grace".into())],
            vec![None, Some("unknown".into())],
            vec![Some("100".into()), Some("alan".into())],
        ],
        ..QueryResult::default()
    }
}

/// A workspace window, the way `main` opens one: the workspace inside a
/// `Root`, so the layer a dialog opens into is really there.
struct WorkspaceWindow {
    window: WindowHandle<Root>,
    view: Entity<Workspace>,
}

impl WorkspaceWindow {
    /// Reach the workspace itself, with the window the `Root` holds it in.
    fn update<R>(
        &self,
        cx: &mut TestAppContext,
        update: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> gpui_kit::Result<R> {
        self.window.update(cx, |_, window, cx| {
            self.view
                .update(cx, |workspace, cx| update(workspace, window, cx))
        })
    }
}

fn workspace(cx: &mut TestAppContext) -> WorkspaceWindow {
    workspace_from(cx, WorkspaceState::default())
}

/// A workspace window built from an injected state, the way `main` builds it
/// from the file — so no test ever reads the developer's own workspace.
fn workspace_from(cx: &mut TestAppContext, state: WorkspaceState) -> WorkspaceWindow {
    cx.update(|cx| {
        init_ui(cx);
        crate::keymap::bind(cx);
    });

    let state = std::cell::RefCell::new(Some(state));
    let view = std::cell::RefCell::new(None);
    let window = cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), |window, cx| {
        let state = state.borrow_mut().take().expect("the state is taken once");
        let workspace = cx.new(|cx| Workspace::with_state_for_test(state, window, cx));
        *view.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    // The crash dialog needs the root layer the window above just built.
    // `update_window` (not `update`) avoids borrowing the root view,
    // which the dialog itself needs to update.
    cx.update_window(window.into(), |_, window, cx| {
        Workspace::report_crash(window, cx)
    })
    .unwrap();
    let view = view.into_inner().expect("the workspace is built above");

    WorkspaceWindow { window, view }
}

/// A workspace restored from `state`, with `connections` saved in a scratch
/// config directory so the reconnect can find them. The directory must outlive
/// the workspace, so it is handed back.
fn restored_workspace(
    cx: &mut TestAppContext,
    state: WorkspaceState,
    connections: Vec<ConnectionConfig>,
) -> (ScratchDir, WorkspaceWindow) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());
    crate::db::store::save(&connections, crate::db::store::ticket())
        .expect("could not save the test connections");
    let handle = workspace_from(cx, state);
    (dir, handle)
}

/// Open a connection to a database of its own from the active tab, the way
/// the connection manager does when its Connect button succeeds.
fn connect(cx: &mut TestAppContext, handle: &WorkspaceWindow) -> TempDatabase {
    connect_with_safety(cx, handle, SafetyMode::default())
}

/// The same, on a connection whose write mode is `safety`.
fn connect_with_safety(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    safety: SafetyMode,
) -> TempDatabase {
    let database = runtime::block_on(TempDatabase::new());
    let config = ConnectionConfig {
        safety,
        ..database.config()
    };
    connect_config(cx, handle, config);
    database
}

/// The same, on a connection named `name`, which is what a user gives one so
/// its tab does not read as its database alone.
fn connect_named(cx: &mut TestAppContext, handle: &WorkspaceWindow, name: &str) -> TempDatabase {
    let database = runtime::block_on(TempDatabase::new());
    let config = ConnectionConfig {
        name: name.to_string(),
        ..database.config()
    };
    connect_config(cx, handle, config);
    database
}

/// Connect the active connection-manager tab with `config`.
fn connect_config(cx: &mut TestAppContext, handle: &WorkspaceWindow, config: ConnectionConfig) {
    let connection = Arc::new(
        runtime::block_on(Connection::open(config, None))
            .expect("could not open the test database"),
    );

    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");

    welcome.update(cx, |_, cx| cx.emit(WelcomeEvent::Connected(connection)));
    cx.run_until_parked();
}

/// Open a session inside a workspace, which is where the `Root` an
/// `AlertDialog` needs lives.
fn workspace_session(cx: &mut TestAppContext) -> (TempDatabase, WorkspaceWindow, Entity<Session>) {
    workspace_session_with_safety(cx, SafetyMode::default())
}

/// The same, on a connection that handles writes the way `safety` says.
fn workspace_session_with_safety(
    cx: &mut TestAppContext,
    safety: SafetyMode,
) -> (TempDatabase, WorkspaceWindow, Entity<Session>) {
    let handle = workspace(cx);
    let database = connect_with_safety(cx, &handle, safety);

    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the active tab should be a session");
    cx.run_until_parked();

    (database, handle, session)
}

/// Put `sql` in a workspace session's editor and hand it the keyboard.
fn prepare_workspace_editor(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    session: &Entity<Session>,
    sql: &str,
) {
    let session = session.clone();
    let sql = sql.to_string();
    cx.update_window(handle.window.into(), |_, window, cx| {
        session.update(cx, |session, cx| {
            session.prepare_active_editor_for_test(&sql, window, cx);
        });
    })
    .unwrap();
}

/// Close a workspace session's tab by index, the way its ✕ does.
fn close_workspace_tab(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    session: &Entity<Session>,
    index: usize,
) {
    let session = session.clone();
    cx.update_window(handle.window.into(), |_, window, cx| {
        session.update(cx, |session, cx| {
            session.close_tab_for_test(index, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
}

/// Open a query tab in a workspace session; the new tab becomes the active one.
fn open_workspace_tab(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    session: &Entity<Session>,
) {
    let session = session.clone();
    cx.update_window(handle.window.into(), |_, window, cx| {
        session.update(cx, |session, cx| {
            session.open_tab_for_test(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
}

/// Make tab `index` the active one in a workspace session.
fn activate_workspace_tab(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    session: &Entity<Session>,
    index: usize,
) {
    let session = session.clone();
    cx.update_window(handle.window.into(), |_, window, cx| {
        session.update(cx, |session, cx| {
            session.activate_tab_for_test(index, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
}

/// Run `sql` in the active tab of a workspace session, the way the run
/// shortcut does, and leave the buffer empty again so the tab is not dirty.
fn run_in_tab(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    session: &Entity<Session>,
    sql: &str,
) {
    prepare_workspace_editor(cx, handle, session, sql);
    press_workspace(cx, handle, "secondary-enter");
    prepare_workspace_editor(cx, handle, session, "");
}

/// Whether a workspace session's active tab has a transaction open.
fn transaction(cx: &mut TestAppContext, session: &Entity<Session>) -> TxnState {
    session.read_with(cx, |session, cx| session.active_transaction_for_test(cx))
}

fn press_workspace(cx: &mut TestAppContext, handle: &WorkspaceWindow, keystroke: &str) {
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.press(keystroke, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// Type `text` wherever the keyboard is.
fn type_into_workspace(cx: &mut TestAppContext, handle: &WorkspaceWindow, text: &str) {
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.input(text, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// The launcher, holding `configs`, with the caret in its search box.
fn launcher_with(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    configs: Vec<ConnectionConfig>,
) -> gpui_kit::Entity<crate::ui::welcome::Welcome> {
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(configs, cx)
    });
    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| welcome.focus(window, cx));
        window.draw(cx).clear(cx);
    })
    .unwrap();
    welcome
}

/// Send `action` to whatever holds the keyboard, as a menu item does.
fn dispatch_workspace(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    action: Box<dyn gpui_kit::Action>,
) {
    cx.update_window(handle.window.into(), move |_, window, cx| {
        window.draw(cx).clear(cx);
        window.dispatch_action(action, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn click_workspace(cx: &mut TestAppContext, handle: &WorkspaceWindow, id: impl Into<ElementId>) {
    let id = id.into();
    cx.update_window(handle.window.into(), move |_, window, cx| {
        window.draw(cx).clear(cx);
        window.click(id, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// Open a dialog body in a window of its own, put the keyboard on its first
/// box the way opening the dialog does, press escape, and say whether the
/// body asked to be dismissed.
fn escape_dismisses<V, E>(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    focus: impl FnOnce(&V, &mut Window, &mut App),
    dismissed: fn(&E) -> bool,
) -> bool
where
    V: gpui_kit::Render + gpui_kit::EventEmitter<E>,
    E: 'static,
{
    cx.update(|cx| {
        init_ui(cx);
        crate::keymap::bind(cx);
    });
    let handle = cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), build);
    let heard = std::rc::Rc::new(std::cell::Cell::new(false));
    handle
        .update(cx, |view, window, cx| {
            let heard = heard.clone();
            cx.subscribe_self(move |_, event: &E, _| {
                if dismissed(event) {
                    heard.set(true);
                }
            })
            .detach();
            focus(view, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    heard.get()
}

fn workspace_dialog_open(cx: &mut TestAppContext, handle: &WorkspaceWindow) -> bool {
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.has_active_dialog(cx)
    })
    .unwrap()
}

fn titles(cx: &mut TestAppContext, handle: &WorkspaceWindow) -> Vec<String> {
    handle
        .update(cx, |workspace, _, cx| workspace.tab_titles_for_test(cx))
        .unwrap()
}

fn labels(cx: &mut TestAppContext, handle: &WorkspaceWindow) -> Vec<String> {
    handle
        .update(cx, |workspace, _, cx| workspace.tab_labels_for_test(cx))
        .unwrap()
}

fn active(cx: &mut TestAppContext, handle: &WorkspaceWindow) -> usize {
    handle
        .update(cx, |workspace, _, _| workspace.active_for_test())
        .unwrap()
}

/// Open a connection-manager tab, as File › New Connection does.
fn new_connection(cx: &mut TestAppContext, handle: &WorkspaceWindow) {
    handle
        .update(cx, |workspace, window, cx| {
            workspace.open_connect_tab_for_test(window, cx)
        })
        .unwrap();
}

/// Refresh the active session, as `Cmd`/`Ctrl`+`R` and Database › Refresh do.
fn refresh_active(cx: &mut TestAppContext, handle: &WorkspaceWindow) {
    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the active tab should be a session");
    session.update(cx, |session, cx| session.refresh(cx));
}

/// Open a query tab in the active session, as `Cmd`/`Ctrl`+`T` does.
fn new_query(cx: &mut TestAppContext, handle: &WorkspaceWindow) {
    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the active tab should be a session");
    handle
        .update(cx, |_, window, cx| {
            session.update(cx, |session, cx| session.new_query_tab(window, cx))
        })
        .unwrap();
}

fn click(cx: &mut TestAppContext, handle: &WorkspaceWindow, id: &'static str) {
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.click(id, cx);
    })
    .unwrap();
}

/// Reopen the test database and count the rows in `items`, the way the test
/// above checks that refresh did not run an INSERT sitting in a query tab.
async fn other_count(database: &TempDatabase) -> i64 {
    let connection = Connection::open(database.config(), None)
        .await
        .expect("could not reopen the test database");
    let result = connection
        .run_query("select count(*) as n from items")
        .await
        .expect("could not count the rows");
    connection.close().await;
    result.rows[0][0]
        .as_ref()
        .expect("count(*) should not be null")
        .parse()
        .expect("count(*) should be a number")
}

/// Stage `value` in a cell of the open table view's grid.
///
/// The selection and the editor are two separate frames on purpose: focus
/// moves when a frame is drawn, so doing both at once would leave the table
/// holding the focus and blur the editor straight back out again.
fn stage_cell(
    cx: &mut TestAppContext,
    view: &gpui_kit::Entity<crate::ui::table_view::TableView>,
    row: usize,
    col: usize,
    value: &str,
) {
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    stage_grid_cell(cx, &grid, row, col, value);
}

/// [`stage_cell`] on any grid: a table tab's, or a query tab's result.
fn stage_grid_cell(
    cx: &mut TestAppContext,
    grid: &Entity<crate::ui::data_grid::DataGrid>,
    row: usize,
    col: usize,
    value: &str,
) {
    // Editing starts from a click in the grid, which focuses it and selects
    // the cell.
    grid.downgrade()
        .update_in(cx, |grid, window, cx| {
            grid.focus_for_test(window, cx);
            grid.select_cell_for_test(row, col, cx);
        })
        .unwrap();
    cx.run_until_parked();

    // A double click on the selected cell opens the editor over it.
    grid.downgrade()
        .update_in(cx, |grid, window, cx| {
            grid.begin_edit_for_test(row, col, window, cx);
            grid.set_editor_value_for_test(value, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

/// The active query tab's result editor, and the grid it draws.
fn result_edits(
    cx: &mut TestAppContext,
    handle: WindowHandle<Session>,
) -> (
    Entity<crate::ui::result_edits::ResultEdits>,
    Entity<crate::ui::data_grid::DataGrid>,
) {
    let edits = handle
        .update(cx, |session, _, cx| {
            session.active_result_edits_for_test(cx)
        })
        .unwrap()
        .expect("a query tab has a result editor");
    let grid = edits.read_with(cx, |edits, _| edits.grid_for_test());
    (edits, grid)
}

/// Put the focus on a grid, with any open cell editor folded in.
fn focus_grid_entity(cx: &mut TestAppContext, grid: &Entity<crate::ui::data_grid::DataGrid>) {
    grid.downgrade()
        .update_in(cx, |grid, window, cx| {
            grid.commit_editor(cx);
            grid.focus_for_test(window, cx);
        })
        .unwrap();
}

/// Put the focus back on the grid itself, the way clicking out of a cell
/// editor and back onto the table does.
fn focus_grid(cx: &mut TestAppContext, view: &gpui_kit::Entity<crate::ui::table_view::TableView>) {
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    grid.downgrade()
        .update_in(cx, |grid, window, cx| {
            grid.commit_editor(cx);
            grid.focus_for_test(window, cx);
        })
        .unwrap();
}

/// The `id` column of the `items` row with this name, read through a second
/// connection.
async fn id_of(database: &TempDatabase, name: &str) -> Option<String> {
    let connection = Connection::open(database.config(), None)
        .await
        .expect("could not reopen the test database");
    let result = connection
        .run_query(&format!(
            "select id from items where name = {}",
            crate::db::quote_literal(name)
        ))
        .await
        .expect("could not read the row");
    connection.close().await;
    result.rows.first().and_then(|row| row[0].clone())
}

/// The `name` column of `items` for a row, read through a second connection.
async fn name_of(database: &TempDatabase, id: i64) -> Option<String> {
    let connection = Connection::open(database.config(), None)
        .await
        .expect("could not reopen the test database");
    let result = connection
        .run_query(&format!("select name from items where id = {id}"))
        .await
        .expect("could not read the row");
    connection.close().await;
    result.rows[0][0].clone()
}

/// The `payload` column of `items` for a row, read back as raw bytes through
/// a second connection.
async fn payload_of(database: &TempDatabase, id: i64) -> Option<Vec<u8>> {
    let connection = Connection::open(database.config(), None)
        .await
        .expect("could not reopen the test database");
    let bytes = connection
        .fetch_binary(
            "SELECT payload FROM items WHERE id = ?",
            vec![Some(id.to_string())],
        )
        .await
        .expect("could not read the row");
    connection.close().await;
    bytes
}

/// Run a statement through a second connection, the way another client would.
fn run_external(database: &TempDatabase, sql: &str) {
    runtime::block_on(async {
        let connection = Connection::open(database.config(), None)
            .await
            .expect("could not open a second connection to the test database");
        connection
            .run_query(sql)
            .await
            .expect("the statement failed");
        connection.close().await;
    });
}

/// Open a table tab on a table the seed data does not have, created here.
fn table_view_on(
    cx: &mut TestAppContext,
    name: &'static str,
    create: &str,
) -> (
    TempDatabase,
    gpui_kit::WindowHandle<Session>,
    gpui_kit::Entity<crate::ui::table_view::TableView>,
) {
    let (database, handle) = session_with_objects(cx);
    run_external(&database, create);

    handle
        .update(cx, |session, _, cx| {
            session.set_metadata_for_test(
                vec!["main".to_string()],
                vec![DatabaseObject {
                    schema: None,
                    name: name.into(),
                    kind: ObjectKind::Table,
                }],
                cx,
            );
        })
        .unwrap();

    let id = gpui_kit::SharedString::from(format!("object-{name}"));
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.click(id, cx);
    })
    .unwrap();

    let view = handle
        .update(cx, |session, _, cx| session.active_table_view(cx))
        .unwrap()
        .expect("clicking a table should open a table view");

    (database, handle, view)
}

/// Select a cell the way clicking one does, with the grid holding the focus.
fn select_cell(
    cx: &mut TestAppContext,
    view: &gpui_kit::Entity<crate::ui::table_view::TableView>,
    row: usize,
    col: usize,
) {
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    grid.downgrade()
        .update_in(cx, |grid, window, cx| {
            grid.focus_for_test(window, cx);
            grid.select_cell_for_test(row, col, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

/// The row the grid is highlighting, and the cell the selection sits on.
fn selection(
    cx: &mut TestAppContext,
    view: &gpui_kit::Entity<crate::ui::table_view::TableView>,
) -> (Option<usize>, Option<(usize, usize)>) {
    view.read_with(cx, |view, cx| {
        view.grid_for_test().read(cx).selection_for_test(cx)
    })
}

/// The rows picked out for a row command, in display order.
fn picked(
    cx: &mut TestAppContext,
    view: &gpui_kit::Entity<crate::ui::table_view::TableView>,
) -> Vec<usize> {
    view.read_with(cx, |view, cx| {
        view.grid_for_test().read(cx).rows_selected_for_test(cx)
    })
}

/// Whether the grid itself holds the keyboard, rather than a cell editor or a
/// checkbox that was clicked.
fn grid_focused(
    cx: &mut TestAppContext,
    handle: WindowHandle<Session>,
    view: &gpui_kit::Entity<crate::ui::table_view::TableView>,
) -> bool {
    let grid = view.read_with(cx, |view, _| view.grid_for_test());
    cx.update_window(handle.into(), |_, window, cx| {
        grid.read(cx).is_focused_for_test(window, cx)
    })
    .unwrap()
}

/// What the app last put on the clipboard.
fn clipboard(cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
}

/// Click the pick box beside `row_ix`, the way a user checks a row out.
fn pick_row(cx: &mut TestAppContext, handle: WindowHandle<Session>, row_ix: usize) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.click(("pick", row_ix), cx);
    })
    .unwrap();
}

/// Export the open table, answering the save dialog with `path`.
fn export_table(
    cx: &mut TestAppContext,
    view: &gpui_kit::Entity<crate::ui::table_view::TableView>,
    format: Format,
    path: &std::path::Path,
) {
    view.update(cx, |view, cx| view.export(format, cx));
    cx.simulate_new_path_selection({
        let path = path.to_path_buf();
        move |_directory| Some(path)
    });
    cx.run_until_parked();
}

/// The same, for the rows picked out in the grid.
fn export_picked_rows(
    cx: &mut TestAppContext,
    view: &gpui_kit::Entity<crate::ui::table_view::TableView>,
    format: Format,
    path: &std::path::Path,
) {
    view.update(cx, |view, cx| view.export_picked(format, cx));
    cx.simulate_new_path_selection({
        let path = path.to_path_buf();
        move |_directory| Some(path)
    });
    cx.run_until_parked();
}

/// Export the active query tab's shown result, answering the save dialog with
/// `path`.
fn export_query_result(
    cx: &mut TestAppContext,
    session: &Entity<Session>,
    format: Format,
    path: &std::path::Path,
) {
    let panel = session
        .read_with(cx, |session, _| session.active_panel_for_test())
        .expect("the session should have an active tab");
    panel.update(cx, |panel, cx| panel.export_result(format, cx));
    cx.simulate_new_path_selection({
        let path = path.to_path_buf();
        move |_directory| Some(path)
    });
    cx.run_until_parked();
}

/// Shift-click `row_ix`'s pick box, which takes everything between it and the
/// last row picked.
fn pick_through(cx: &mut TestAppContext, handle: WindowHandle<Session>, row_ix: usize) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        // Lets Shift go afterwards, as the keyboard would, so the next click
        // is a plain one.
        window.click_with_modifiers(("pick", row_ix), shift, cx);
    })
    .unwrap();
}

/// Drag from one row's pick box to another's, the way a run of rows is swept.
fn sweep_rows(cx: &mut TestAppContext, handle: WindowHandle<Session>, from: usize, to: usize) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        let from = window.find(("pick", from)).bounds().center();
        let to = window.find(("pick", to)).bounds().center();
        window.drag(from, to, cx);
    })
    .unwrap();
}

/// Click a row away from its pick box — on its first cell — with `modifiers`.
fn click_row(
    cx: &mut TestAppContext,
    handle: WindowHandle<Session>,
    row_ix: usize,
    modifiers: Modifiers,
) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.click_with_modifiers(("row", row_ix), modifiers, cx);
    })
    .unwrap();
}

/// Right-click a point in the window and let the menu that opens draw.
fn right_click_at(
    cx: &mut TestAppContext,
    handle: WindowHandle<Session>,
    at: impl FnOnce(&mut Window) -> Point<Pixels>,
) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        let position = at(window);
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Right,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseUpEvent {
                button: MouseButton::Right,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
    // The menu is built, and takes the keyboard, a frame after the click.
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    cx.run_until_parked();
}

/// Right-click a row's first value cell, just past its pick box.
fn right_click_cell(cx: &mut TestAppContext, handle: WindowHandle<Session>, row_ix: usize) {
    right_click_at(cx, handle, |window| {
        let row = window.find(("row", row_ix)).bounds();
        point(row.left() + px(60.), row.center().y)
    });
}

/// Put one saved SQLite connection in the manager's list.
fn saved_connection(cx: &mut TestAppContext, handle: &WorkspaceWindow) -> (TempDatabase, Uuid) {
    let database = runtime::block_on(TempDatabase::new());
    let config = database.config();
    let id = config.id;

    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(vec![config], cx)
    });

    (database, id)
}

/// Add a filter to the open table view, the way filling in a line of the bar
/// does, and wait for the page it re-reads.
/// Type a term into a table view's search box and apply it, the way Enter
/// in the box does.
fn set_search(
    cx: &mut TestAppContext,
    view: &gpui_kit::Entity<crate::ui::table_view::TableView>,
    term: &str,
) {
    let term = term.to_string();
    // `set_search_for_test` needs a window, which `update` alone does not
    // give, so it goes through the view's handle like `add_filter` does.
    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_search_for_test(&term, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

fn add_filter(
    cx: &mut TestAppContext,
    view: &gpui_kit::Entity<crate::ui::table_view::TableView>,
    column: &str,
    operator: Operator,
    value: &str,
) {
    let filters = view.read_with(cx, |view, _| view.filters_for_test());
    let (column, value) = (column.to_string(), value.to_string());
    filters
        .downgrade()
        .update_in(cx, |filters, window, cx| {
            filters.add_filter_for_test(&column, operator, &value, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

/// What the grid asked to be shown in the value dialog.
fn pending_value(cx: &mut TestAppContext) -> crate::ui::value_dialog::ValueRequest {
    cx.update(|cx| crate::ui::value_dialog::pending(cx))
        .expect("no value is waiting to be shown")
}

/// Open a table tab inside a workspace, which is what builds the dialog.
fn workspace_table(
    cx: &mut TestAppContext,
) -> (
    TempDatabase,
    WorkspaceWindow,
    gpui_kit::Entity<crate::ui::table_view::TableView>,
) {
    let handle = workspace(cx);
    let database = connect(cx, &handle);

    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the active tab should be a session");
    cx.run_until_parked();

    cx.update_window(handle.window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("object-items", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let view = session
        .read_with(cx, |session, cx| session.active_table_view(cx))
        .expect("clicking a table should open a table view");

    (database, handle, view)
}

/// Draw the workspace, which is what picks the value up and builds the dialog.
fn draw_workspace(cx: &mut TestAppContext, handle: &WorkspaceWindow) {
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// The quick switcher over `session`, built the way opening it does but without
/// the dialog around it, so a test can choose an item and see what it did.
fn switcher_view(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    session: &Entity<Session>,
) -> Entity<crate::ui::quick_switcher::QuickSwitcherView> {
    let session = session.clone();
    cx.update_window(handle.window.into(), |_, window, cx| {
        cx.new(|cx| crate::ui::quick_switcher::QuickSwitcherView::new(session, window, cx))
    })
    .unwrap()
}

/// Put `sql` in the active editor and the caret at `cursor`.
fn prepare_editor(
    cx: &mut TestAppContext,
    handle: WindowHandle<Session>,
    sql: &str,
    cursor: usize,
) {
    handle
        .update(cx, |session, window, cx| {
            session.prepare_active_editor_for_test(sql, window, cx);
            if let Some(editor) = session.active_editor_for_test(cx) {
                editor.update(cx, |editor, cx| editor.set_cursor_for_test(cursor, cx));
            }
        })
        .unwrap();
}

/// The active query tab's buffer.
fn buffer(cx: &mut TestAppContext, handle: WindowHandle<Session>) -> String {
    handle
        .update(cx, |session, _, cx| {
            session
                .active_editor_for_test(cx)
                .expect("a query tab has an editor")
                .read(cx)
                .sql(cx)
        })
        .unwrap()
}

/// The buffer after pressing `keys` in one holding `sql`, the caret at
/// `cursor`.
fn buffer_after(cx: &mut TestAppContext, sql: &str, cursor: usize, keys: &[&str]) -> String {
    let (_database, handle) = session_with_objects(cx);
    prepare_editor(cx, handle, sql, cursor);
    for key in keys {
        press(cx, handle, key);
        cx.run_until_parked();
    }
    buffer(cx, handle)
}

/// Run one statement from a fresh buffer and wait for its result.
fn run_sql(cx: &mut TestAppContext, handle: WindowHandle<Session>, sql: &str) {
    prepare_editor(cx, handle, sql, 0);
    press(cx, handle, "secondary-enter");
    cx.run_until_parked();
}

/// Draw the session once, so a pane that builds a bad element fails here
/// rather than only when a human opens it.
fn draw(cx: &mut TestAppContext, handle: WindowHandle<Session>) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
}

/// Open the editor on a new connection, and wait for it to draw.
fn new_connection_editor(cx: &mut TestAppContext, handle: &WorkspaceWindow) -> Entity<Welcome> {
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");
    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.new_connection_for_test(window, cx)
        });
    })
    .unwrap();
    draw_workspace(cx, handle);
    welcome
}

/// Pick `engine` in the open editor and fill its database field in.
fn fill_editor(
    cx: &mut TestAppContext,
    handle: &WorkspaceWindow,
    welcome: &Entity<Welcome>,
    engine: Engine,
    database: &str,
) {
    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| {
                editor.fill_for_test(engine, database, window, cx)
            })
        });
    })
    .unwrap();
}

fn editor_status(cx: &mut TestAppContext, welcome: &Entity<Welcome>) -> String {
    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, _| editor.status_for_test())
    })
}
