//! A table opened from the sidebar: the grid, paged, with no editor.
//!
//! Paging, a row limit, single-column sorting, the filter bar, and the buffer
//! model for inline edits: the grid stages what is typed into it and this view
//! turns the staged cells, new rows, and deletions into `UPDATE`/`INSERT`/
//! `DELETE`, on leaving the row or on demand. The statements live in [`sql`],
//! exports in [`export`], and the status line in [`footer`].

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::input::{
    InputEvent, InputState, NumberInputEvent, NumberStep, StepAction, TextareaState,
};
use gpui_kit::component::table::ColumnSort;
use gpui_kit::component::{ResizableState, h_resizable, resizable_panel, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Window, actions, div,
    px,
};

use std::collections::HashSet;

use crate::db::query::Cell;
use crate::db::schema::ColumnDef;
use crate::db::{Connection, DatabaseObject, ForeignKeyDef, ObjectKind, RowKey, runtime};
use crate::settings::{self, Settings};
use crate::ui::data_grid::{
    BinaryPreviewRequested, ColumnInfo, ColumnInfos, Copied, DataGrid, DuplicateRow,
    ExportRequested, FilterByValue, GridEdit, GridNavigate, Pasted, SortRequested, Sorting,
    StagedRow,
};
use crate::ui::filter_bar::{FilterBar, FilterSpec, FiltersChanged, Operator};
use crate::ui::value_dialog;

mod count;
mod export;
mod footer;
mod row_panel;
mod sql;
mod sql_preview;
#[cfg(test)]
mod test_support;
mod toolbar;

pub(crate) use count::RowCount;
pub(crate) use row_panel::RowPanel;
use row_panel::RowPanelEvent;

actions!(
    zippa_db,
    [
        ApplyEdits,
        DiscardEdits,
        PreviewEdits,
        EditCell,
        SetNull,
        CancelEdit,
        InsertRow,
        DeleteRows,
        RestoreRows,
        ToggleRowPanel,
        FirstPage,
        PreviousPage,
        NextPage,
        LastPage
    ]
);

/// Count the changes in hand as the user sees them: new rows, edited rows,
/// deleted rows. Parts with nothing in them are left out.
pub(crate) fn change_summary(edited: usize, inserted: usize, deleted: usize) -> String {
    let mut parts = Vec::new();
    if inserted > 0 {
        parts.push(format!("{inserted} new"));
    }
    if edited > 0 {
        parts.push(format!("{edited} edited"));
    }
    if deleted > 0 {
        parts.push(format!("{deleted} deleted"));
    }

    let rows = inserted + edited + deleted;
    let unit = if rows == 1 { "row" } else { "rows" };
    match parts.len() {
        0 => String::new(),
        1 => format!("{} {unit}", parts[0]),
        _ => format!("{} {unit}", parts.join(", ")),
    }
}

/// The same counts, in the past tense, for the footer after a write.
pub(crate) fn applied_summary(edited: usize, inserted: usize, deleted: usize) -> String {
    let summary = change_summary(edited, inserted, deleted);
    if summary.is_empty() {
        return "Nothing to write".to_string();
    }
    format!("Wrote {summary}")
}

/// A write built and waiting for the user to say yes, on a connection that
/// confirms writes.
#[derive(Debug, Clone)]
struct Confirming {
    /// Statements and the values bound to them, in the order they will run.
    statements: Vec<(String, Vec<Cell>)>,
    /// The cells the statements write, as they were when the write was
    /// built, for the grid once they have run. Only these become the loaded
    /// values: anything typed while the question was up, or while the write
    /// was on its way, is still to be written.
    written: Vec<StagedRow>,
    /// Whether the page has to be read again afterwards.
    stale: bool,
    /// What the footer says once the statements have run.
    summary: String,
    /// What the panel asks before they run.
    question: String,
}

/// Something that would replace the rows in the grid, held back because the
/// rows in hand have edits that have not been written.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    Reload,
    Page(usize),
    Sort(Option<(String, ColumnSort)>),
    Limit(usize),
    Filter,
    /// The term as submitted: the box may hold different text by the time
    /// the answer comes, and only the submitted term is applied.
    Search(String),
    /// Throwing every staged edit away, which is the whole point rather than
    /// a side effect.
    Discard,
}

impl Pending {
    /// What this would do to the page, for the question in the footer.
    fn label(&self) -> &'static str {
        match self {
            Pending::Reload => "Refreshing",
            Pending::Page(_) => "Turning the page",
            Pending::Sort(_) => "Sorting",
            Pending::Limit(_) => "Changing the row limit",
            Pending::Filter => "Filtering",
            Pending::Search(_) => "Searching",
            Pending::Discard => "Discarding",
        }
    }
}

/// What a table view asks its owner to do, since opening or reusing a tab is
/// the session's job, not the view's own.
pub(crate) enum TableViewEvent {
    /// A cell's foreign key was followed; `filter` selects the matching row
    /// in `object` once its tab is open.
    NavigateToForeignKey {
        object: DatabaseObject,
        filter: FilterSpec,
    },
    /// The footer asked for `object`'s structure tab, which is the session's
    /// to open or bring forward — a table's data tab and its structure tab are
    /// different tabs.
    ViewStructure { object: DatabaseObject },
    /// A read, write, or export failed, and the footer says so. The session
    /// raises it as a toast only when the tab is not in front.
    Failed(String),
}

impl EventEmitter<TableViewEvent> for TableView {}

pub struct TableView {
    connection: Arc<Connection>,
    filters: Entity<FilterBar>,
    /// The quick-search box in the toolbar.
    search_input: Entity<InputState>,
    /// The search term as last applied. Empty means no search: the box may
    /// hold unapplied text, but only this narrows rows. It is kept across
    /// reloads, pages, and sorts the way the filters are.
    search: String,
    object: DatabaseObject,
    grid: Entity<DataGrid>,
    /// The side panel that lays the focused row out one field per column.
    row_panel: Entity<RowPanel>,
    row_panel_visible: bool,
    columns_pane: Entity<ResizableState>,
    limit_input: Entity<InputState>,
    limit: usize,
    /// Limit steps recorded but not yet applied to the box. Page Up and
    /// Page Down arrive as ten step events in one burst (gpui-kit 1.2);
    /// they are totalled and applied once at the end of the effect cycle,
    /// so the magnitude step does not compound across its thresholds.
    pending_limit_steps: i32,
    page: usize,
    /// Column and direction of the current `ORDER BY`.
    sort: Option<(String, ColumnSort)>,
    /// Rows the last page returned, used to decide whether there is a next one.
    loaded_rows: usize,
    /// How many rows the filters and search match, for the footer.
    total: RowCount,
    /// The filters and search `total` was counted under (`count_key`).
    counted_for: Option<String>,
    /// Counts row counts, so one overtaken by a newer one is dropped.
    count_read: u64,
    /// Set by a page turn, sort, or limit change for the read it starts:
    /// those keep the count, since they do not change which rows match.
    keep_count: bool,
    loading: bool,
    /// Counts a read or write in flight, for the footer's `Loading… 12 s`.
    busy_clock: crate::ui::busy::ElapsedTicker,
    error: Option<String>,
    /// How a row of this table can be addressed by a write; `None` until the
    /// server has been asked.
    row_key: Option<RowKey>,
    /// Which read of `row_key` is the current one. A database switch starts a
    /// second read while the first may still be in flight; whichever lands
    /// last must not overwrite the answer for the table now on screen.
    row_key_read: u64,
    /// Counts page reads, so one overtaken by a newer read — a sort or filter
    /// changed while the first page was still on its way — is dropped
    /// rather than shown under the newer sort and filters.
    page_read: u64,
    /// The same for the foreign keys, which a database switch reads again.
    foreign_keys_read: u64,
    /// The same for the column definitions.
    column_defs_read: u64,
    /// The table's own column definitions, for the headers' tooltips; `None`
    /// until the server has answered, and empty when it could not.
    column_defs: Option<Vec<ColumnDef>>,
    /// Column names and driver type names of the page in the grid, kept so a
    /// write can quote its columns and cast its parameters.
    columns: Vec<String>,
    column_types: Vec<String>,
    /// This table's own foreign keys, read once per table opened; `None`
    /// until the server has answered, like `row_key`.
    foreign_keys: Option<Vec<ForeignKeyDef>>,
    /// Row identifiers of the loaded page, when the key is one; indexed the
    /// same way the grid indexes its rows.
    key_values: Vec<Cell>,
    /// Driver type name of that identifier, for the cast Postgres wants.
    key_type: Option<String>,
    committing: bool,
    /// What the last write did, for the footer.
    notice: Option<String>,
    /// A whole-table export being written, for the footer.
    exporting: Option<export::Exporting>,
    /// Counts exports, so one let go by a database switch cannot report into
    /// the view once it ends.
    export_read: u64,
    /// An action waiting on an answer about the staged edits it would lose.
    pending: Option<Pending>,
    /// A write waiting on an answer about whether to run at all.
    confirming: Option<Confirming>,
    /// Whether the statements Apply would run are shown above the footer.
    show_sql: bool,
    /// The read-only box they are shown in.
    sql_preview: Entity<TextareaState>,
    /// The text last put in `sql_preview`, so it is only reset on a change
    /// (resetting it would move the caret and scroll back to the top).
    sql_preview_shown: String,
    /// A column to select once a page lands, set by a schema search that opened
    /// this table and cleared once the grid has it.
    reveal: Option<String>,
}

impl TableView {
    pub fn new(
        connection: Arc<Connection>,
        object: DatabaseObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let grid = cx.new(|cx| {
            DataGrid::with_sorting(Sorting::Delegated, connection.config.engine, window, cx)
        });
        cx.subscribe_in(&grid, window, Self::on_sort_requested)
            .detach();
        cx.subscribe_in(&grid, window, Self::on_grid_edit).detach();
        // A cell being typed into changes what Apply would write, so an open
        // SQL preview redraws with each keystroke; nothing else needs to.
        let editor = grid.read(cx).editor().clone();
        cx.observe(&editor, |this: &mut Self, _, cx| {
            if this.show_sql {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe_in(&grid, window, Self::on_grid_navigate)
            .detach();
        cx.subscribe_in(&grid, window, Self::on_grid_export)
            .detach();
        cx.subscribe_in(&grid, window, Self::on_grid_pasted)
            .detach();
        cx.subscribe_in(&grid, window, Self::on_filter_by_value)
            .detach();
        cx.subscribe_in(&grid, window, Self::on_duplicate_row)
            .detach();
        cx.subscribe_in(&grid, window, Self::on_grid_copied)
            .detach();
        cx.subscribe_in(&grid, window, Self::on_binary_preview_requested)
            .detach();
        // The grid quotes copies for this connection's engine, and names this
        // table in a SQL `INSERT` copy; only this view knows either.
        let target = crate::db::sql::qualified_name(
            object.schema.as_deref(),
            &object.name,
            connection.config.engine,
        );
        grid.update(cx, |grid, cx| grid.set_table(Some(target), cx));

        let row_panel = cx.new(|cx| RowPanel::new(grid.clone(), window, cx));
        cx.subscribe_in(&row_panel, window, Self::on_row_panel_event)
            .detach();

        let filters = cx.new(|cx| FilterBar::new(window, cx));
        cx.subscribe_in(&filters, window, Self::on_filters_changed)
            .detach();

        // Applied on Enter rather than per keystroke, like the filter bar's
        // value boxes and the row limit: a half-typed term never runs a
        // query of its own.
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search all columns…"));
        cx.subscribe_in(&search_input, window, Self::on_search_event)
            .detach();

        // A table takes the page size the settings had when it was opened;
        // changing the setting later leaves open tables where they are.
        let limit = Settings::global(cx)
            .page_size
            .clamp(1, settings::MAX_PAGE_SIZE);

        let limit_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx)
                .default_value(limit.to_string())
                .min(1.);
            // Stepping is caller-controlled (see `on_limit_step`): with a
            // step on the state itself, the kit steps the box internally
            // and emits `InputEvent::Change`, which `on_limit_event`
            // ignores to avoid firing a query per keystroke while typing —
            // and Page Up's ten internal steps compound the magnitude
            // step across its thresholds (990 becomes 1900, not 1090).
            input.set_step(None::<NumberStep>, window, cx);
            input
        });
        cx.subscribe_in(&limit_input, window, Self::on_limit_event)
            .detach();
        cx.subscribe_in(&limit_input, window, Self::on_limit_step)
            .detach();

        let mut view = Self {
            connection,
            filters,
            search_input,
            search: String::new(),
            object,
            grid,
            row_panel,
            // The last open/closed choice, app-wide, so closing the panel
            // once is not undone by every table opened after it.
            row_panel_visible: !crate::ui::layout::current(cx).row_panel_hidden,
            columns_pane: cx.new(|_| ResizableState::default()),
            limit_input,
            limit,
            pending_limit_steps: 0,
            page: 0,
            sort: None,
            loaded_rows: 0,
            total: RowCount::Unknown,
            counted_for: None,
            count_read: 0,
            keep_count: false,
            loading: false,
            busy_clock: Default::default(),
            error: None,
            row_key: None,
            row_key_read: 0,
            page_read: 0,
            foreign_keys_read: 0,
            column_defs_read: 0,
            column_defs: None,
            columns: Vec::new(),
            column_types: Vec::new(),
            foreign_keys: None,
            key_values: Vec::new(),
            key_type: None,
            committing: false,
            notice: None,
            exporting: None,
            export_read: 0,
            pending: None,
            confirming: None,
            show_sql: false,
            sql_preview: cx.new(|cx| TextareaState::new(window, cx)),
            sql_preview_shown: String::new(),
            reveal: None,
        };
        view.load_row_key(cx);
        view.load_foreign_keys(cx);
        view.load_column_defs(cx);
        view
    }

    fn on_row_panel_event(
        &mut self,
        _: &Entity<RowPanel>,
        event: &RowPanelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RowPanelEvent::CloseRequested => self.set_row_panel_visible(false, cx),
        }
    }

    fn on_toggle_row_panel(&mut self, _: &ToggleRowPanel, _: &mut Window, cx: &mut Context<Self>) {
        self.set_row_panel_visible(!self.row_panel_visible, cx);
    }

    /// Show or hide the row panel, and remember the choice for the next table
    /// tab and the next launch (the workspace folds the layout into its saved
    /// state).
    pub(super) fn set_row_panel_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.row_panel_visible = visible;
        crate::ui::layout::update(cx, |layout| layout.row_panel_hidden = !visible);
        cx.notify();
    }

    pub fn object(&self) -> &DatabaseObject {
        &self.object
    }

    /// Ask the session for this table's structure tab, the same tab the
    /// sidebar's row menu opens.
    fn view_structure(&mut self, cx: &mut Context<Self>) {
        cx.emit(TableViewEvent::ViewStructure {
            object: self.object.clone(),
        });
    }

    /// Point the view at a new connection, as when the database is switched.
    pub fn set_connection(&mut self, connection: Arc<Connection>, cx: &mut Context<Self>) {
        self.connection = connection;
        self.page = 0;
        self.sort = None;
        // A table of the same name in another database is another table, so
        // the key is read again rather than carried over.
        self.row_key = None;
        self.sync_editable(cx);
        self.foreign_keys = None;
        // Anything the old database was asked about is about a table that is no
        // longer here: a held action, a write waiting on an answer, and the
        // footing they left behind all name the old table's rows.
        self.pending = None;
        self.confirming = None;
        self.notice = None;
        self.error = None;
        self.reveal = None;
        // An export under way reads the old database: it is stopped, and its
        // file is not written.
        self.cancel_export(cx);
        self.exporting = None;
        self.column_defs = None;
        self.forget_count();
        self.load_row_key(cx);
        self.load_foreign_keys(cx);
        self.load_column_defs(cx);
    }

    /// Ask the server how a row of this table can be addressed, then load it.
    ///
    /// Read once per table rather than per page: the answer only changes when
    /// the table's own definition does.
    fn load_row_key(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.busy_clock.start();
        self.row_key_read += 1;
        let read = self.row_key_read;
        cx.notify();

        let connection = self.connection.clone();
        let object = self.object.clone();
        let task = runtime::spawn(async move { connection.row_key(&object).await });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                // Answering for a connection this view has since left: the
                // newer read owns `row_key` and the reload.
                if this.row_key_read != read {
                    return;
                }
                // A table whose key could not be read is shown, just not
                // written to; the reason sits in the footer.
                this.row_key = Some(match result {
                    Ok(Ok(key)) => key,
                    Ok(Err(_)) | Err(_) => RowKey::Unavailable("the primary key could not be read"),
                });

                this.sync_editable(cx);
                this.sync_column_info(cx);
                this.reload(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Ask the server for this table's foreign keys, once per table opened —
    /// the row menu needs them to offer a jump to the referenced row.
    fn load_foreign_keys(&mut self, cx: &mut Context<Self>) {
        let connection = self.connection.clone();
        let object = self.object.clone();
        let task = runtime::spawn(async move { connection.foreign_keys(&object).await });
        self.foreign_keys_read += 1;
        let read = self.foreign_keys_read;

        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if this.foreign_keys_read != read {
                    return;
                }
                this.foreign_keys = Some(match result {
                    Ok(Ok(keys)) => keys,
                    Ok(Err(_)) | Err(_) => Vec::new(),
                });
                this.sync_foreign_keys(cx);
                this.sync_column_info(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Ask the server for this table's column definitions, once per table
    /// opened, for the headers' tooltips. A failure leaves the headers with
    /// the driver's type alone.
    fn load_column_defs(&mut self, cx: &mut Context<Self>) {
        let connection = self.connection.clone();
        let object = self.object.clone();
        let task = runtime::spawn(async move { connection.table_columns(&object).await });
        self.column_defs_read += 1;
        let read = self.column_defs_read;

        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if this.column_defs_read != read {
                    return;
                }
                this.column_defs = Some(match result {
                    Ok(Ok(columns)) => columns,
                    Ok(Err(_)) | Err(_) => Vec::new(),
                });
                this.sync_column_info(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Hand the grid what the schema says about each column — primary key,
    /// foreign key target, nullability, default — from whichever of the key,
    /// foreign key, and column reads have landed.
    fn sync_column_info(&mut self, cx: &mut Context<Self>) {
        let own_schema = match self.connection.config.engine {
            _ if self.object.schema.is_some() => self.object.schema.clone(),
            crate::db::Engine::Postgres => Some("public".to_string()),
            crate::db::Engine::MySql => Some(self.connection.config.database.clone()),
            crate::db::Engine::Sqlite => None,
        };
        let info = column_infos(
            own_schema.as_deref(),
            self.row_key.as_ref(),
            self.foreign_keys.as_deref().unwrap_or_default(),
            self.column_defs.as_deref().unwrap_or_default(),
        );
        self.grid
            .update(cx, |grid, cx| grid.set_column_info(info, cx));
    }

    /// Tell the grid which of its current columns are backed by a
    /// single-column foreign key, from whichever of the schema read and the
    /// page load has landed last.
    ///
    /// Composite foreign keys are left out: the filter bar only describes one
    /// column per row, so there is no filter a jump could pre-set for them.
    fn sync_foreign_keys(&mut self, cx: &mut Context<Self>) {
        let Some(foreign_keys) = &self.foreign_keys else {
            return;
        };

        let fk_columns: HashSet<usize> = self
            .columns
            .iter()
            .enumerate()
            .filter_map(|(index, name)| {
                foreign_keys
                    .iter()
                    .any(|fk| fk.columns.len() == 1 && fk.columns[0] == *name)
                    .then_some(index)
            })
            .collect();

        self.grid
            .update(cx, |grid, cx| grid.set_foreign_keys(fk_columns, cx));
    }

    /// Hand the grid this view's answer to [`Self::is_editable`]. The footer
    /// asks the view and the grid asks itself, so every change to what the
    /// view decides on has to end here or the two disagree.
    fn sync_editable(&mut self, cx: &mut Context<Self>) {
        let editable = self.is_editable();
        self.grid
            .update(cx, |grid, cx| grid.set_editable(editable, cx));
    }

    /// Whether rows of this table can be written back.
    fn is_editable(&self) -> bool {
        !self.connection.config.safety.is_read_only()
            && self.object.kind == ObjectKind::Table
            && matches!(&self.row_key, Some(key) if key.is_available())
    }

    /// Why the table is read-only, when it is and the user should know.
    fn read_only_reason(&self) -> Option<&'static str> {
        if self.connection.config.safety.is_read_only() {
            return Some("this connection is read-only");
        }
        match &self.row_key {
            Some(RowKey::Unavailable(reason)) => Some(reason),
            _ => None,
        }
    }

    /// `reload` as the next step of work that has just finished (a write
    /// that went stale, a page read again for its search), so the footer's
    /// clock keeps counting from when that work began.
    fn reload_chained(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.reload(cx);
    }

    /// Rebuild the paging SQL and re-run it. Also the table half of the
    /// session's refresh action.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        // A reload chained onto work still in flight (the row-key read, a
        // commit) keeps counting from when that work began.
        if !self.loading && !self.committing {
            self.busy_clock.start();
        }
        self.loading = true;
        self.error = None;
        self.notice = None;
        self.grid.update(cx, |grid, cx| grid.set_loading(true, cx));
        cx.notify();

        // Whether this read carries the applied search: it cannot when the
        // columns are not known yet, and the page it lands then has to be
        // read again once they are, or the search box would show a term
        // the rows do not answer to.
        let searched = !self.search.trim().is_empty() && !self.columns.is_empty();
        let keep = std::mem::take(&mut self.keep_count);
        // New filters, a search, or a refresh: a count still on its way is
        // about the rows as they were, so it must not land beside these.
        if !keep {
            self.forget_count();
        }
        let (sql, params) = self.query_with_params(cx);
        let connection = self.connection.clone();
        let task = runtime::spawn(async move { connection.run_query_with(&sql, params).await });
        self.page_read += 1;
        let read = self.page_read;

        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                if this.page_read != read {
                    return;
                }
                this.loading = false;
                this.grid.update(cx, |grid, cx| grid.set_loading(false, cx));
                match result {
                    Ok(Ok(mut query_result)) => {
                        this.take_key_column(&mut query_result);
                        this.loaded_rows = query_result.row_count();
                        this.columns = query_result.columns.clone();
                        this.column_types = query_result.column_types.clone();
                        let columns = this.columns.clone();
                        this.filters
                            .update(cx, |filters, cx| filters.set_columns(&columns, cx));
                        let column_types = this.column_types.clone();
                        this.row_panel.update(cx, |panel, cx| {
                            panel.sync_columns(&columns, &column_types, window, cx)
                        });
                        this.sync_foreign_keys(cx);
                        // The rows come back already ordered, so the grid is
                        // told what order they are in: it rebuilds its headers
                        // from scratch and would otherwise show the column as
                        // unsorted and restart its cycle on the next click.
                        let sort = this.sort.clone();
                        this.grid.update(cx, |grid, cx| {
                            grid.set_sorted_result(query_result, sort, cx)
                        });
                        this.apply_reveal(cx);
                        if !searched && !this.search.trim().is_empty() {
                            this.reload_chained(cx);
                        } else {
                            this.update_count(keep, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        this.loaded_rows = 0;
                        this.forget_count();
                        // A failed read does not change the table's shape,
                        // so the last known columns stand: clearing them
                        // would drop the applied search — and the filters'
                        // types — from the retry query, and the table
                        // would come back unfiltered while the box still
                        // shows the term.
                        let message = crate::db::health::describe(&error);
                        this.error = Some(message.clone());
                        this.grid.update(cx, |grid, cx| grid.clear(cx));
                        cx.emit(TableViewEvent::Failed(message));
                    }
                    Err(_) => this.error = Some("loading the table was cancelled".into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Hold `action` back when the page has edits it would throw away.
    ///
    /// Returns true when it was held: the footer then asks what to do with the
    /// edits, and the answer either runs the action or drops it.
    fn hold(&mut self, action: Pending, cx: &mut Context<Self>) -> bool {
        // What is half-typed counts as an edit too, so it is folded in before
        // the question is asked.
        self.grid.update(cx, |grid, cx| grid.commit_editor(cx));
        if self.grid.read(cx).pending(cx) == 0 {
            return false;
        }

        self.pending = Some(action);
        cx.notify();
        true
    }

    /// Throw the staged edits away and do what was held back.
    fn discard_and_continue(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.pending.take() else {
            return;
        };

        self.grid.update(cx, |grid, cx| grid.discard(cx));
        // A Confirm Writes question built from the dropped edits must not
        // outlive them, or its Apply would write what was just discarded.
        self.confirming = None;
        // Nothing is staged now, so these run straight through their own
        // guard rather than asking again.
        match action {
            Pending::Reload => self.reread(cx),
            Pending::Page(page) => self.go(page, cx),
            Pending::Sort(sort) => self.apply_sort(sort, cx),
            Pending::Limit(limit) => self.set_limit(limit, cx),
            Pending::Filter => self.apply_filters(cx),
            Pending::Search(term) => self.apply_search_term(term, cx),
            Pending::Discard => {
                self.notice = None;
                cx.notify();
            }
        }
    }

    /// Drop what was held back and leave the page as it is, edits and all.
    fn keep_edits(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.pending.take() else {
            return;
        };

        // A header click moves the sort marker before the view hears about it,
        // so a refused sort has to put the marker back on the sort the rows
        // are really in.
        if matches!(action, Pending::Sort(_)) {
            let sort = self.sort.clone();
            self.grid
                .update(cx, |grid, cx| grid.set_sort_marker(sort, cx));
        }
        cx.notify();
    }

    /// Reread the page, asking first when that would lose staged edits.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.hold(Pending::Reload, cx) {
            return;
        }
        self.reread(cx);
    }

    /// A refresh: the rows, and the column definitions the headers show,
    /// which a schema change may have altered since the table was opened.
    fn reread(&mut self, cx: &mut Context<Self>) {
        self.load_column_defs(cx);
        self.reload(cx);
    }

    /// Whether the grid holds edits that were never written, so a close should
    /// ask before throwing them away.
    pub(crate) fn has_staged_edits(&self, cx: &App) -> bool {
        self.grid.read(cx).has_unsaved_edits(cx)
    }

    /// Select `column` in the grid once the page is there.
    ///
    /// A schema search opens the table and asks straight away; the page is
    /// still loading at that point, so the ask is remembered and applied when
    /// the rows arrive.
    pub(crate) fn reveal_column(&mut self, column: &str, cx: &mut Context<Self>) {
        self.reveal = Some(column.to_string());
        self.apply_reveal(cx);
    }

    /// Apply a remembered column once the grid has it, and forget it then.
    fn apply_reveal(&mut self, cx: &mut Context<Self>) {
        let Some(column) = self.reveal.clone() else {
            return;
        };
        if self
            .grid
            .update(cx, |grid, cx| grid.reveal_column(&column, cx))
        {
            self.reveal = None;
        }
    }

    /// Order the rows by `sort` on the server, from the first page.
    fn apply_sort(&mut self, sort: Option<(String, ColumnSort)>, cx: &mut Context<Self>) {
        if self.hold(Pending::Sort(sort.clone()), cx) {
            return;
        }

        self.sort = sort;
        // Sorting reorders the whole table, so the old page number is
        // meaningless.
        self.page = 0;
        self.keep_count = true;
        self.reload(cx);
    }

    /// Read `limit` rows a page, from the first page.
    fn set_limit(&mut self, limit: usize, cx: &mut Context<Self>) {
        if self.hold(Pending::Limit(limit), cx) {
            return;
        }

        self.limit = limit;
        self.page = 0;
        self.keep_count = true;
        self.reload(cx);
    }

    /// Start a row the user fills in by hand.
    fn insert_row(&mut self, cx: &mut Context<Self>) {
        if !self.is_editable() {
            return;
        }
        self.notice = None;
        self.grid.update(cx, |grid, cx| grid.add_draft(cx));
    }

    fn on_insert_row(&mut self, _: &InsertRow, _window: &mut Window, cx: &mut Context<Self>) {
        self.insert_row(cx);
    }

    /// Write every staged row.
    pub(crate) fn commit(&mut self, cx: &mut Context<Self>) {
        self.commit_rows(None, cx);
    }

    /// Write the staged rows, or only `rows` when given.
    fn commit_rows(&mut self, rows: Option<&[usize]>, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }

        // Whatever is half-typed counts as an edit; folding it in first is
        // what makes leaving a cell and leaving the row the same thing.
        self.grid.update(cx, |grid, cx| grid.commit_editor(cx));

        let write = match self.build_write(rows, cx) {
            Ok(Some(write)) => write,
            Ok(None) => return,
            Err(message) => {
                self.error = Some(message);
                cx.notify();
                return;
            }
        };

        // On a connection that confirms writes, the statements go on screen
        // instead of to the server, and wait there for an answer.
        if self.connection.config.safety.confirms_writes() {
            self.error = None;
            self.notice = None;
            self.confirming = Some(write);
            cx.notify();
            return;
        }

        self.run_write(write, cx);
    }

    /// The write the staged rows (or only `rows`) make, statements in the
    /// order they run. `None` when nothing is staged; an error when a row
    /// cannot be addressed or the only change is an empty new row.
    ///
    /// Both Apply and the SQL preview build through here, so what the
    /// preview shows is what Apply would send.
    fn build_write(&self, rows: Option<&[usize]>, cx: &App) -> Result<Option<Confirming>, String> {
        // A row marked for deletion is not edited: whatever was typed into it
        // goes with it.
        let deletions: Vec<usize> = if rows.is_none() {
            self.grid.read(cx).deletions(cx)
        } else {
            Vec::new()
        };

        // The open cell editor counts as if finished: Apply folds it in
        // before building, and the preview must show the same thing without
        // folding it in while it draws.
        let (staged, drafts) = self.grid.read(cx).staged_with_editor(cx);
        let staged: Vec<StagedRow> = staged
            .into_iter()
            .filter(|staged| rows.is_none_or(|rows| rows.contains(&staged.row)))
            .filter(|staged| !deletions.contains(&staged.row))
            .collect();

        // A row being built by hand belongs to no row of the page, so it is
        // written only when the whole page is.
        let drafts: Vec<Vec<(usize, Cell)>> = if rows.is_none() { drafts } else { Vec::new() };

        if staged.is_empty() && drafts.is_empty() && deletions.is_empty() {
            return Ok(None);
        }

        let mut statements = Vec::with_capacity(staged.len() + drafts.len() + deletions.len());
        for row in &staged {
            let Some((sql, params)) = self.update_statement(row, cx) else {
                return Err("this row cannot be addressed, so it was not written".into());
            };
            statements.push((sql, params));
        }

        let mut inserted = 0;
        for draft in &drafts {
            // A row with nothing typed into it has nothing to say; it stays on
            // screen to be filled in.
            let Some((sql, params)) = self.insert_statement(draft) else {
                continue;
            };
            inserted += 1;
            statements.push((sql, params));
        }

        for row in &deletions {
            let Some((sql, params)) = self.delete_statement(*row, cx) else {
                return Err("this row cannot be addressed, so it was not deleted".into());
            };
            statements.push((sql, params));
        }

        if statements.is_empty() {
            return Err("the new row is empty, so there was nothing to write".into());
        }

        let rows = staged.len();
        // Editing a key column changes what addresses the row, and Postgres
        // moves a row's `ctid` when it rewrites it, so either way the page in
        // hand is stale and has to be read again. So is a page that gained or
        // lost a row: only the server knows what it ended up holding. And
        // so is one that wrote a blob: the staged value is hex text, and
        // applying it to the baseline would leave the cell showing hex
        // instead of the value's stand-in.
        let stale = inserted > 0
            || !deletions.is_empty()
            || matches!(self.row_key, Some(RowKey::RowId("ctid")))
            || staged.iter().any(|staged| self.touches_key(staged))
            || staged.iter().any(|staged| self.touches_blob(staged));

        Ok(Some(Confirming {
            summary: applied_summary(rows, inserted, deletions.len()),
            question: change_summary(rows, inserted, deletions.len()),
            statements,
            written: staged,
            stale,
        }))
    }

    /// Run a built write and put what it did into the grid.
    fn run_write(&mut self, write: Confirming, cx: &mut Context<Self>) {
        let Confirming {
            statements,
            written,
            stale,
            summary,
            question: _,
        } = write;

        self.committing = true;
        self.busy_clock.start();
        self.error = None;
        self.notice = None;
        cx.notify();

        let connection = self.connection.clone();
        let task = runtime::spawn(async move {
            // There is no transaction on a connection yet, so a statement that
            // fails leaves the ones before it written; the error says which.
            for (position, (sql, params)) in statements.into_iter().enumerate() {
                let affected = connection.execute(&sql, params).await?;
                if affected != 1 {
                    anyhow::bail!(
                        "row {} matched {affected} rows instead of one; \
                         it may have changed since it was read",
                        position + 1
                    );
                }
            }
            Ok::<(), anyhow::Error>(())
        });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, _window, cx| {
                this.committing = false;
                match result {
                    Ok(Ok(())) => {
                        this.notice = Some(summary);
                        if stale {
                            this.reload_chained(cx);
                        } else {
                            this.grid
                                .update(cx, |grid, cx| grid.apply_staged(&written, cx));
                            // An edit can move a row out of the filters, so
                            // the total is asked for again; the page itself
                            // has not changed, so it cannot answer.
                            this.count_rows(false, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        // The statements before the one that failed were
                        // kept, so the total may have moved.
                        this.count_rows(false, cx);
                        let message = crate::db::health::describe(&error);
                        this.error = Some(message.clone());
                        cx.emit(TableViewEvent::Failed(message));
                    }
                    Err(_) => this.error = Some("the write was cancelled".into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Mark the rows the grid has picked out for deletion.
    fn delete_rows(&mut self, cx: &mut Context<Self>) {
        if self.committing || !self.is_editable() {
            return;
        }
        self.notice = None;
        self.grid.update(cx, |grid, cx| grid.delete_selected(cx));
    }

    /// Take the deletion mark off the rows the grid has picked out.
    fn restore_rows(&mut self, cx: &mut Context<Self>) {
        if self.committing || !self.is_editable() {
            return;
        }
        self.grid.update(cx, |grid, cx| grid.restore_selected(cx));
    }

    fn on_delete_rows(&mut self, _: &DeleteRows, _window: &mut Window, cx: &mut Context<Self>) {
        self.delete_rows(cx);
    }

    fn on_restore_rows(&mut self, _: &RestoreRows, _window: &mut Window, cx: &mut Context<Self>) {
        self.restore_rows(cx);
    }

    /// Run the write that is waiting to be confirmed.
    fn confirm_write(&mut self, cx: &mut Context<Self>) {
        let Some(write) = self.confirming.take() else {
            return;
        };
        self.run_write(write, cx);
    }

    /// Drop the write that is waiting; the edits stay staged to try again.
    fn cancel_write(&mut self, cx: &mut Context<Self>) {
        if self.confirming.take().is_none() {
            return;
        }
        self.notice = Some("Not written".into());
        cx.notify();
    }

    fn on_grid_edit(
        &mut self,
        _: &Entity<DataGrid>,
        event: &GridEdit,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // On an auto-apply connection, leaving a row is what writes it,
            // the way a form field applies when you tab out of it. A staged
            // connection keeps the edit until it is applied by hand.
            GridEdit::RowLeft { row } => {
                if self.connection.config.safety.auto_applies() {
                    self.commit_rows(Some(&[*row]), cx);
                } else {
                    cx.notify();
                }
            }
            // A write waiting on its question was built from the staged
            // changes undo or redo just replaced, so it is dropped rather
            // than left to write what is no longer staged.
            GridEdit::Restored => {
                if self.confirming.take().is_some() {
                    self.notice = Some("Not written: the staged changes moved".into());
                }
                cx.notify();
            }
            GridEdit::Staged | GridEdit::RowFocused(_) => cx.notify(),
        }
    }

    /// The grid's menu asked for the picked rows to be exported.
    fn on_grid_export(
        &mut self,
        _: &Entity<DataGrid>,
        event: &ExportRequested,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.export_picked(event.format, cx);
    }

    /// The row menu asked for the rows with (or without) a cell's value: one
    /// more filter on the bar, which re-reads the table through the same
    /// staged-edit guard as any other filter change.
    fn on_filter_by_value(
        &mut self,
        _: &Entity<DataGrid>,
        event: &FilterByValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (operator, value) = match (&event.value, event.exclude) {
            (Some(value), false) => (Operator::Equals, value.as_str()),
            (Some(value), true) => (Operator::NotEquals, value.as_str()),
            (None, false) => (Operator::IsNull, ""),
            (None, true) => (Operator::IsNotNull, ""),
        };
        self.filters.update(cx, |filters, cx| {
            filters.add_filled(&event.column, operator, value, window, cx)
        });
    }

    /// The row menu asked for a copy of a row to finish by hand. The key is
    /// left out so the server assigns a new one, as it would for Add Row.
    fn on_duplicate_row(
        &mut self,
        _: &Entity<DataGrid>,
        event: &DuplicateRow,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The reload a write or a read ends with replaces the rows, drafts
        // included, so a row started now would vanish unwritten.
        if self.committing || self.loading {
            self.notice = Some(
                "Row not duplicated: wait for the table to finish loading, then try again".into(),
            );
            cx.notify();
            return;
        }
        let skip: HashSet<usize> = match &self.row_key {
            Some(RowKey::Columns(key)) => self
                .columns
                .iter()
                .enumerate()
                .filter(|(_, name)| key.contains(name))
                .map(|(index, _)| index)
                .collect(),
            _ => HashSet::new(),
        };
        self.grid
            .update(cx, |grid, cx| grid.add_draft_from(event.row, &skip, cx));
    }

    /// A paste staged cells; the footer says how many, and what it left out.
    fn on_grid_pasted(
        &mut self,
        _: &Entity<DataGrid>,
        event: &Pasted,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some(event.message.clone());
        cx.notify();
    }

    /// A copy went to the clipboard; the footer says what it was.
    fn on_grid_copied(
        &mut self,
        _: &Entity<DataGrid>,
        event: &Copied,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some(event.message.clone());
        cx.notify();
    }

    /// The value dialog opened on a binary cell it could only describe; if
    /// the row can still be addressed by its key, re-read the real bytes and
    /// replace the dialog with a preview of them. On a writable table the
    /// replacement dialog can also stage a file's bytes on the cell, through
    /// the same staged-edit path a typed value takes.
    fn on_binary_preview_requested(
        &mut self,
        _: &Entity<DataGrid>,
        event: &BinaryPreviewRequested,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((sql, params)) = self.binary_select(event.row, &event.column, cx) else {
            return;
        };

        let column: SharedString = event.column.clone().into();
        let connection = self.connection.clone();
        let save_binary = self.grid.read(cx).is_writable(cx).then(|| {
            let grid = self.grid.downgrade();
            let row = event.row;
            let column_name = event.column.clone();
            // The result the dialog opened on: a reload between here and
            // the save moves the rows, so the grid refuses a save built on
            // this count rather than staging onto the wrong row.
            let generation = self.grid.read(cx).result_generation();
            Rc::new(move |bytes: Vec<u8>, cx: &mut App| {
                let Some(grid) = grid.upgrade() else {
                    return false;
                };
                grid.update(cx, |grid, cx| {
                    grid.stage_binary_cell(row, &column_name, bytes, generation, cx)
                })
            }) as value_dialog::SaveBinary
        });
        let task = runtime::spawn(async move { connection.fetch_binary(&sql, params).await });

        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(bytes))) = task.await else {
                return;
            };
            this.update(cx, |_, cx| {
                value_dialog::open_binary(column, bytes, save_binary, cx)
            })
            .ok();
        })
        .detach();
    }

    /// A jump to a foreign key's referenced row was asked for from the row
    /// menu. Resolved here, since this is the one place that holds both the
    /// table's own foreign keys and its current column layout; where to open
    /// it is the session's call, so it goes out as an event.
    fn on_grid_navigate(
        &mut self,
        _: &Entity<DataGrid>,
        event: &GridNavigate,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(foreign_keys) = &self.foreign_keys else {
            return;
        };
        let Some(name) = self.columns.get(event.col) else {
            return;
        };
        let Some(fk) = foreign_keys
            .iter()
            .find(|fk| fk.columns.len() == 1 && fk.columns[0] == *name)
        else {
            return;
        };
        // A malformed catalog entry can name no referenced column; there is
        // nothing to filter on then.
        let Some(referenced) = fk.referenced_columns.first() else {
            return;
        };
        let Some(Some(value)) = self
            .grid
            .read(cx)
            .baseline_row(event.row, cx)
            .and_then(|row| row.get(event.col).cloned())
        else {
            return;
        };

        cx.emit(TableViewEvent::NavigateToForeignKey {
            object: DatabaseObject {
                schema: fk.referenced_schema.clone(),
                name: fk.referenced_table.clone(),
                kind: ObjectKind::Table,
            },
            filter: FilterSpec {
                column: referenced.clone(),
                operator: Operator::Equals,
                value,
            },
        });
    }

    /// Replace this table's filters with one already filled in, e.g. a
    /// foreign key jump from another table's row menu.
    pub(crate) fn apply_external_filter(
        &mut self,
        filter: FilterSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filters.update(cx, |filters, cx| {
            filters.set_filter(&filter.column, filter.operator, &filter.value, window, cx)
        });
    }

    /// This table's filters as they stand, for `workspace.json`.
    pub(crate) fn filters(&self, cx: &App) -> Vec<FilterSpec> {
        self.filters.read(cx).specs(cx)
    }

    /// Put back the filters a restored tab had, keeping every one of them —
    /// unlike [`Self::apply_external_filter`], which replaces the lot with a
    /// single foreign key jump.
    pub(crate) fn restore_filters(
        &mut self,
        filters: Vec<FilterSpec>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filters
            .update(cx, |bar, cx| bar.set_filters(&filters, window, cx));
    }

    fn on_apply_edits(&mut self, _: &ApplyEdits, _window: &mut Window, cx: &mut Context<Self>) {
        self.commit(cx);
    }

    /// Throw the staged edits away, asking first (in the footer, like the
    /// other actions that would lose them) when more than one row would be
    /// lost. Undo brings them back, but only until the page is read again,
    /// so a slip of the key still gets a question.
    fn on_discard_edits(&mut self, _: &DiscardEdits, _window: &mut Window, cx: &mut Context<Self>) {
        // A cell still being typed into is a staged edit too, so it counts
        // toward whether to ask.
        self.grid.update(cx, |grid, cx| grid.commit_editor(cx));
        let (edited, inserted, deleted) = self.grid.read(cx).pending_counts(cx);
        if edited + inserted + deleted <= 1 {
            self.discard_now(cx);
            return;
        }
        self.pending = Some(Pending::Discard);
        cx.notify();
    }

    /// Drop every staged edit, with no question.
    pub(super) fn discard_now(&mut self, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| grid.discard(cx));
        self.confirming = None;
        self.notice = None;
        cx.notify();
    }

    fn on_edit_cell(&mut self, _: &EditCell, window: &mut Window, cx: &mut Context<Self>) {
        self.grid
            .update(cx, |grid, cx| grid.edit_selected(window, cx));
    }

    fn on_set_null(&mut self, _: &SetNull, window: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| grid.set_null(window, cx));
    }

    fn on_cancel_edit(&mut self, _: &CancelEdit, window: &mut Window, cx: &mut Context<Self>) {
        self.grid
            .update(cx, |grid, cx| grid.cancel_editor(window, cx));
    }

    /// Re-run the page with the filters as they now stand.
    fn on_filters_changed(
        &mut self,
        _: &Entity<FilterBar>,
        _: &FiltersChanged,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_filters(cx);
    }

    /// Read the table again through the filter bar, from the first page.
    fn apply_filters(&mut self, cx: &mut Context<Self>) {
        if self.hold(Pending::Filter, cx) {
            return;
        }

        // A filter changes which rows there are, so the page number it had is
        // about a different set of rows.
        self.page = 0;
        self.reload(cx);
    }

    fn on_search_event(
        &mut self,
        _input: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::PressEnter { .. }) {
            return;
        }

        self.apply_search(cx);
    }

    /// Read the table again with the search box's term, from the first page.
    ///
    /// A search changes which rows there are, so the page number it had is
    /// about a different set of rows, and it goes through the same staged-edit
    /// guard as a filter: an empty term clears the search rather than
    /// narrowing on nothing. The term is read once, here, so a retype while
    /// the guard's question is open does not replace what was submitted.
    fn apply_search(&mut self, cx: &mut Context<Self>) {
        let term = self.search_input.read(cx).value().trim().to_string();
        if self.hold(Pending::Search(term.clone()), cx) {
            return;
        }
        self.apply_search_term(term, cx);
    }

    /// Apply a term already submitted: the guard has answered, so this runs
    /// straight through rather than asking again.
    fn apply_search_term(&mut self, term: String, cx: &mut Context<Self>) {
        self.search = term;
        self.page = 0;
        self.reload(cx);
    }

    /// Empty the search box and read the table again without a search.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.search_input.clone();
        input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
        });
        self.apply_search(cx);
    }

    fn on_sort_requested(
        &mut self,
        _: &Entity<DataGrid>,
        event: &SortRequested,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sort = match event.sort {
            ColumnSort::Default => None,
            sort => Some((event.column.clone(), sort)),
        };
        self.apply_sort(sort, cx);
    }

    fn on_limit_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Applied on Enter rather than per keystroke, so typing "1000" does not
        // fire queries for 1, 10, and 100 on the way.
        if !matches!(event, InputEvent::PressEnter { .. }) {
            return;
        }

        let Ok(limit) = input.read(cx).value().trim().parse::<usize>() else {
            return;
        };
        let limit = limit.clamp(1, settings::MAX_PAGE_SIZE);
        if limit == self.limit {
            return;
        }

        self.set_limit(limit, cx);
    }

    /// A click on the number input's +/- buttons, an arrow key, or Page
    /// Up/Down. Like typing, stepping only edits the box; `Enter` applies
    /// it (see `on_limit_event`), so no step fires a query of its own. Page
    /// Up and Page Down arrive as ten step events in one burst; the burst
    /// is totalled and applied to the box once when the effect cycle ends,
    /// at the magnitude the box started from, so it does not compound
    /// across the magnitude thresholds the way ten separate steps would.
    fn on_limit_step(
        &mut self,
        _input: &Entity<InputState>,
        event: &NumberInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let NumberInputEvent::Step(action) = event;
        let first = self.pending_limit_steps == 0;
        self.pending_limit_steps += match action {
            StepAction::Increment => 1,
            StepAction::Decrement => -1,
        };
        if first {
            cx.defer_in(window, |view, window, cx| {
                view.apply_limit_steps(window, cx)
            });
        }
    }

    fn apply_limit_steps(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let steps = std::mem::take(&mut self.pending_limit_steps);
        if steps == 0 {
            return;
        }
        // Stepping moves from what the box shows, typed or not. The box's
        // number mask admits a fraction ("950.0"), so the base is read as a
        // float: an integer parse would reject it and step from zero. An
        // unparsable box steps up from zero and does not step down, the way
        // the kit's own stepping treated it.
        let shown = self
            .limit_input
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite());
        let base = match shown {
            Some(value) => value,
            None if steps > 0 => 0.,
            None => return,
        };
        let magnitude = if base < 50. {
            1.
        } else if base < 1000. {
            10.
        } else {
            100.
        };
        // Clamped the way Enter clamps, so the box never shows a count
        // Enter would refuse to apply as shown.
        let value = (base + f64::from(steps) * magnitude).clamp(1., settings::MAX_PAGE_SIZE as f64);
        self.limit_input.update(cx, |input, cx| {
            input.set_value(value.to_string(), window, cx);
        });
    }

    fn has_previous(&self) -> bool {
        self.page > 0
    }

    /// A full page suggests there is more; a short one means this is the
    /// end, and so does an exact count that this page reaches.
    fn has_next(&self) -> bool {
        self.loaded_rows >= self.limit
            && self
                .total
                .exact()
                .is_none_or(|total| ((self.page + 1) * self.limit) < total as usize)
    }

    /// The last page's index, once the rows have been counted exactly.
    fn last_page(&self) -> Option<usize> {
        let total = self.total.exact()? as usize;
        Some(total.saturating_sub(1) / self.limit.max(1))
    }

    fn go(&mut self, page: usize, cx: &mut Context<Self>) {
        if page == self.page {
            return;
        }
        if self.hold(Pending::Page(page), cx) {
            return;
        }

        self.page = page;
        self.keep_count = true;
        self.reload(cx);
    }

    fn on_first_page(&mut self, _: &FirstPage, _: &mut Window, cx: &mut Context<Self>) {
        if self.loading || !self.has_previous() {
            return;
        }
        self.go(0, cx);
    }

    fn on_previous_page(&mut self, _: &PreviousPage, _: &mut Window, cx: &mut Context<Self>) {
        if self.loading || !self.has_previous() {
            return;
        }
        self.go(self.page - 1, cx);
    }

    fn on_next_page(&mut self, _: &NextPage, _: &mut Window, cx: &mut Context<Self>) {
        if self.loading || !self.has_next() {
            return;
        }
        self.go(self.page + 1, cx);
    }

    fn on_last_page(&mut self, _: &LastPage, _: &mut Window, cx: &mut Context<Self>) {
        if self.loading || !self.has_next() {
            return;
        }
        if let Some(last) = self.last_page() {
            self.go(last, cx);
        }
    }
}

/// What the schema says about each column, by name: the primary key's
/// columns, foreign keys' targets (`table.column`, with the schema when it is
/// not the table's own, `own_schema`), and each column's declared type,
/// nullability, and default.
fn column_infos(
    own_schema: Option<&str>,
    row_key: Option<&RowKey>,
    foreign_keys: &[ForeignKeyDef],
    columns: &[ColumnDef],
) -> ColumnInfos {
    let mut info = ColumnInfos::new();
    for column in columns {
        info.insert(
            column.name.clone(),
            ColumnInfo {
                nullable: Some(column.nullable),
                default: column.default.clone(),
                declared_type: column.type_name.clone(),
                ..ColumnInfo::default()
            },
        );
    }
    if let Some(RowKey::Columns(key)) = row_key {
        for name in key {
            info.entry(name.clone()).or_default().primary_key = true;
        }
    }
    for fk in foreign_keys {
        let table = match fk.referenced_schema.as_deref() {
            Some(schema) if Some(schema) != own_schema => {
                format!("{schema}.{}", fk.referenced_table)
            }
            _ => fk.referenced_table.clone(),
        };
        // A composite key names its whole column list on each of its columns.
        let target = match fk.referenced_columns.as_slice() {
            [target] => format!("{table}.{target}"),
            targets => format!("{table} ({})", targets.join(", ")),
        };
        // A column in two foreign keys lists both.
        for column in &fk.columns {
            let references = &mut info.entry(column.clone()).or_default().references;
            *references = Some(match references.take() {
                Some(earlier) => format!("{earlier}, {target}"),
                None => target.clone(),
            });
        }
    }
    info
}

impl Focusable for TableView {
    /// The rows are where the keyboard belongs: a tab that has just been
    /// opened, or that a dialog has just closed over, answers the arrows and
    /// the row commands without being clicked into first.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.grid.read(cx).focus_handle(cx)
    }
}

impl Render for TableView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_sql_preview(window, cx);
        let busy = self.error.is_none() && (self.loading || self.committing);
        let elapsed = self.busy_clock.track(busy, cx);
        v_flex()
            .size_full()
            .key_context("TableView")
            .on_action(cx.listener(Self::on_apply_edits))
            .on_action(cx.listener(Self::on_discard_edits))
            .on_action(cx.listener(Self::on_preview_edits))
            .on_action(cx.listener(Self::on_edit_cell))
            .on_action(cx.listener(Self::on_set_null))
            .on_action(cx.listener(Self::on_cancel_edit))
            .on_action(cx.listener(Self::on_insert_row))
            .on_action(cx.listener(Self::on_delete_rows))
            .on_action(cx.listener(Self::on_restore_rows))
            .on_action(cx.listener(Self::on_toggle_row_panel))
            .on_action(cx.listener(Self::on_first_page))
            .on_action(cx.listener(Self::on_previous_page))
            .on_action(cx.listener(Self::on_next_page))
            .on_action(cx.listener(Self::on_last_page))
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().child(if self.row_panel_visible {
                h_resizable("table-view-columns")
                    .with_state(&self.columns_pane)
                    .child(resizable_panel().child(self.grid.clone()))
                    .child(
                        resizable_panel()
                            .size(px(280.))
                            .size_range(px(220.)..px(480.))
                            .child(self.row_panel.clone()),
                    )
                    .into_any_element()
            } else {
                self.grid.clone().into_any_element()
            }))
            .when(self.show_sql, |this| {
                this.child(self.render_sql_preview(cx))
            })
            .when(self.confirming.is_some(), |this| {
                this.child(self.render_confirm(cx))
            })
            .child(self.render_footer(elapsed, cx))
    }
}

#[cfg(test)]
mod column_info_tests {
    use super::*;
    use crate::db::ReferentialAction;

    fn fk(column: &str, schema: &str, table: &str, target: &str) -> ForeignKeyDef {
        ForeignKeyDef {
            name: format!("{column}_{table}"),
            columns: vec![column.into()],
            referenced_schema: Some(schema.into()),
            referenced_table: table.into(),
            referenced_columns: vec![target.into()],
            on_delete: ReferentialAction::NoAction,
            on_update: ReferentialAction::NoAction,
        }
    }

    #[test]
    fn a_foreign_key_names_another_schema_and_every_target() {
        let keys = [
            fk("race_id", "public", "races", "id"),
            fk("owner", "billing", "accounts", "id"),
            fk("owner", "public", "people", "id"),
        ];
        let info = column_infos(Some("public"), None, &keys, &[]);
        assert_eq!(info["race_id"].references.as_deref(), Some("races.id"));
        assert_eq!(
            info["owner"].references.as_deref(),
            Some("billing.accounts.id, people.id")
        );
    }
}
