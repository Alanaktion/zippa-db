//! The Import CSV dialog.
//!
//! Opened from a table's sidebar menu, the schema menu, the Database menu, or
//! `Cmd`/`Ctrl`+`Alt`+`I`. One screen rather than a wizard, so a change in
//! any part — the delimiter, the target table, a column's source — updates
//! the mapping, the preview, and the problems beside it at once:
//!
//! 1. **File** — delimiter, encoding, header row, and how empty fields and a
//!    NULL marker are read; all sniffed from the file, all editable.
//! 2. **Into** — an existing table, or a new one whose columns are inferred
//!    from the file and can be renamed, retyped, keyed, or left out.
//! 3. **Columns** — where each column's value comes from, with a sample and
//!    the problem, in words, beside any column that has one.
//! 4. **Preview** — the first rows exactly as they will be written.
//! 5. **Options** — what a bad row does, what a duplicate key does, and
//!    whether the table is emptied first.
//!
//! "Check" runs the first rows inside a transaction that is always rolled
//! back, so a type or constraint error shows with its line before anything
//! is written. The work runs on [`runtime`] over one dedicated connection
//! (see [`crate::db::import::table`]); this view only reflects it.
//!
//! Split like the other larger views: this file holds the state and what
//! changes it, `render.rs` draws it, and `test_support.rs` the test reach-ins.

mod render;
#[cfg(test)]
mod test_support;

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::IndexPath;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::select::{SearchableVec, SelectEvent, SelectState};
use gpui_kit::prelude::*;
use gpui_kit::{ClipboardItem, Context, Entity, EventEmitter, SharedString, Window, actions};

use crate::db::import::delimited::{self, CsvOptions, DELIMITERS, Encoding, Sample};
use crate::db::import::infer::{self, Inferred};
use crate::db::import::mapping::{
    self, EmptyFields, OnConflict, Problem, Source, TableImport, TargetColumn, TargetTable,
    ValueOptions,
};
use crate::db::import::table::{self, TableProgress, TableSummary};
use crate::db::{Connection, DatabaseObject, ObjectKind, OnError, runtime};
use crate::ui::busy::ElapsedTicker;

actions!(zippa_db, [CloseCsvImport]);

/// How many records are read for the preview, the samples, and inference.
const SAMPLE_ROWS: usize = 1000;
/// How many rows a check runs.
pub const CHECK_ROWS: usize = 1000;
/// How many rows the preview shows.
const PREVIEW_ROWS: usize = 5;

/// What the dialog tells its owner.
pub enum CsvImportEvent {
    /// The user is done with the dialog.
    Dismissed,
    /// A run ended (not a check): the table and the sidebar are stale.
    Finished(DatabaseObject),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    Running { check: bool },
    Done,
}

/// Whether the import writes into a table that exists or one it creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Existing,
    New,
}

type Choice = Entity<SelectState<SearchableVec<SharedString>>>;

/// The source picker's fixed entries, before the file's own columns.
const LEAVE_OUT: usize = 0;
const FIXED_VALUE: usize = 1;
const FIRST_FIELD: usize = 2;

/// One column of an existing table, and where its value comes from.
struct ExistingRow {
    column: TargetColumn,
    source: Choice,
    constant: Entity<InputState>,
}

/// One column of a new table, one per field of the file.
struct NewRow {
    field: usize,
    include: bool,
    key: bool,
    name: Entity<InputState>,
    type_name: Entity<InputState>,
    inferred: Inferred,
}

/// The end of a run or a check.
struct Outcome {
    check: bool,
    summary: Option<TableSummary>,
    failure: Option<String>,
}

pub struct CsvImportView {
    connection: Arc<Connection>,
    path: PathBuf,
    file_name: SharedString,

    options: CsvOptions,
    sample: Option<Sample>,
    sample_error: Option<String>,
    /// Bumped per read, so a slow read that lands after a newer one is
    /// dropped instead of overwriting it.
    sample_generation: u64,
    delimiter: Choice,
    encoding: Choice,
    empty: Choice,
    null_marker: Entity<InputState>,
    trim: bool,

    mode: Mode,
    /// The tables (not views) on the connection, for the target picker.
    tables: Vec<DatabaseObject>,
    table: Choice,
    columns_loading: bool,
    columns_error: Option<String>,
    columns_generation: u64,
    existing: Vec<ExistingRow>,
    new_name: Entity<InputState>,
    new_rows: Vec<NewRow>,

    on_error: OnError,
    on_conflict: OnConflict,
    empty_first: bool,
    empty_confirmed: bool,

    state: State,
    progress: TableProgress,
    outcome: Option<Outcome>,
    abort: Option<tokio::task::AbortHandle>,
    ticker: ElapsedTicker,
    focus: gpui_kit::FocusHandle,
}

impl EventEmitter<CsvImportEvent> for CsvImportView {}

fn choice(
    items: Vec<SharedString>,
    selected: usize,
    searchable: bool,
    window: &mut Window,
    cx: &mut Context<CsvImportView>,
) -> Choice {
    cx.new(|cx| {
        SelectState::new(
            SearchableVec::new(items),
            Some(IndexPath::new(selected)),
            window,
            cx,
        )
        .searchable(searchable)
    })
}

impl CsvImportView {
    /// A dialog for `path`, aimed at `target` when one is given (the table
    /// the user opened it from), otherwise at a new table.
    pub fn new(
        connection: Arc<Connection>,
        path: PathBuf,
        objects: &[DatabaseObject],
        target: Option<DatabaseObject>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let file_name: SharedString = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
            .into();
        let tables: Vec<DatabaseObject> = objects
            .iter()
            .filter(|object| object.kind == ObjectKind::Table)
            .cloned()
            .collect();
        let target_index = target
            .as_ref()
            .and_then(|target| tables.iter().position(|table| table == target));
        let mode = if target_index.is_some() {
            Mode::Existing
        } else {
            Mode::New
        };

        let delimiter = choice(
            DELIMITERS
                .iter()
                .map(|(_, label)| SharedString::from(*label))
                .collect(),
            0,
            false,
            window,
            cx,
        );
        let encoding = choice(
            Encoding::ALL
                .iter()
                .map(|encoding| SharedString::from(encoding.label()))
                .collect(),
            0,
            false,
            window,
            cx,
        );
        let empty = choice(
            EmptyFields::ALL
                .iter()
                .map(|empty| SharedString::from(empty.label()))
                .collect(),
            0,
            false,
            window,
            cx,
        );
        let table = choice(
            tables
                .iter()
                .map(|table| SharedString::from(table.label()))
                .collect(),
            target_index.unwrap_or(0),
            true,
            window,
            cx,
        );
        let null_marker = cx.new(|cx| InputState::new(window, cx).placeholder("none"));
        let stem = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stem = stem.split('.').next().unwrap_or("").to_string();
        let new_name = cx.new(|cx| InputState::new(window, cx).default_value(table_name(&stem)));

        for select in [&delimiter, &encoding, &empty] {
            cx.subscribe_in(
                select,
                window,
                |this, _, _: &SelectEvent<SearchableVec<SharedString>>, window, cx| {
                    this.read_options_changed(window, cx);
                },
            )
            .detach();
        }
        cx.subscribe_in(
            &table,
            window,
            |this, _, _: &SelectEvent<SearchableVec<SharedString>>, window, cx| {
                this.load_columns(window, cx);
            },
        )
        .detach();
        for input in [&null_marker, &new_name] {
            cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
        }

        let mut view = Self {
            connection,
            path,
            file_name,
            options: CsvOptions::default(),
            sample: None,
            sample_error: None,
            sample_generation: 0,
            delimiter,
            encoding,
            empty,
            null_marker,
            trim: false,
            mode,
            tables,
            table,
            columns_loading: false,
            columns_error: None,
            columns_generation: 0,
            existing: Vec::new(),
            new_name,
            new_rows: Vec::new(),
            on_error: OnError::Rollback,
            on_conflict: OnConflict::Fail,
            empty_first: false,
            empty_confirmed: false,
            state: State::Ready,
            progress: TableProgress::default(),
            outcome: None,
            abort: None,
            ticker: ElapsedTicker::default(),
            focus: cx.focus_handle(),
        };
        view.sniff(window, cx);
        if view.mode == Mode::Existing {
            view.load_columns(window, cx);
        }
        view
    }

    /// Put the keyboard on the dialog body, where `escape` is handled.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    // ---- Reading the file -------------------------------------------------

    /// Guess how to read the file, then read its sample that way.
    fn sniff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let task = cx.background_spawn(async move { delimited::sniff(&path) });
        cx.spawn_in(window, async move |this, cx| {
            let sniffed = task.await;
            this.update_in(cx, |this, window, cx| match sniffed {
                Ok(sniffed) => {
                    this.options = sniffed.options;
                    this.show_options(window, cx);
                    this.read_sample(window, cx);
                }
                Err(error) => {
                    this.sample_error = Some(crate::db::health::describe(&error));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Put the sniffed options into the pickers.
    fn show_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let delimiter = DELIMITERS
            .iter()
            .position(|(byte, _)| *byte == self.options.delimiter)
            .unwrap_or(0);
        let encoding = Encoding::ALL
            .iter()
            .position(|encoding| *encoding == self.options.encoding)
            .unwrap_or(0);
        self.delimiter.update(cx, |select, cx| {
            select.set_selected_index(Some(IndexPath::new(delimiter)), window, cx)
        });
        self.encoding.update(cx, |select, cx| {
            select.set_selected_index(Some(IndexPath::new(encoding)), window, cx)
        });
    }

    /// A picker that changes how the file is read moved: read it again.
    fn read_options_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.delimiter.read(cx).selected_index(cx)
            && let Some((byte, _)) = DELIMITERS.get(index.row)
        {
            self.options.delimiter = *byte;
        }
        if let Some(index) = self.encoding.read(cx).selected_index(cx)
            && let Some(encoding) = Encoding::ALL.get(index.row)
        {
            self.options.encoding = *encoding;
        }
        self.read_sample(window, cx);
    }

    fn set_has_header(&mut self, has_header: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.options.has_header = has_header;
        self.read_sample(window, cx);
    }

    fn read_sample(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sample_generation += 1;
        let generation = self.sample_generation;
        let path = self.path.clone();
        let options = self.options;
        self.outcome = None;
        let task =
            cx.background_spawn(async move { delimited::sample(&path, &options, SAMPLE_ROWS) });
        cx.spawn_in(window, async move |this, cx| {
            let sample = task.await;
            this.update_in(cx, |this, window, cx| {
                if this.sample_generation != generation {
                    return;
                }
                match sample {
                    Ok(sample) => {
                        let headers_changed = this
                            .sample
                            .as_ref()
                            .is_none_or(|old| old.headers != sample.headers);
                        this.sample = Some(sample);
                        this.sample_error = None;
                        if headers_changed {
                            this.build_new_rows(window, cx);
                            this.build_existing_rows(None, window, cx);
                        }
                    }
                    Err(error) => {
                        this.sample = None;
                        this.sample_error = Some(crate::db::health::describe(&error));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn headers(&self) -> Vec<String> {
        self.sample
            .as_ref()
            .map(|sample| sample.headers.clone())
            .unwrap_or_default()
    }

    // ---- The target -------------------------------------------------------

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.outcome = None;
        if mode == Mode::New {
            // A brand-new table has nothing to empty or collide with.
            self.on_conflict = OnConflict::Fail;
            self.empty_first = false;
            self.empty_confirmed = false;
        } else if self.existing.is_empty() {
            self.load_columns(window, cx);
        }
        cx.notify();
    }

    fn selected_table(&self, cx: &gpui_kit::App) -> Option<DatabaseObject> {
        let index = self.table.read(cx).selected_index(cx)?;
        self.tables.get(index.row).cloned()
    }

    /// Read the chosen table's columns, then map the file onto them.
    fn load_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(object) = self.selected_table(cx) else {
            self.existing.clear();
            cx.notify();
            return;
        };
        self.columns_generation += 1;
        let generation = self.columns_generation;
        self.columns_loading = true;
        self.columns_error = None;
        self.outcome = None;
        if self.on_conflict == OnConflict::Update {
            self.on_conflict = OnConflict::Fail;
        }
        // Deleting a table's rows was confirmed for that table, not the
        // next one picked.
        self.empty_first = false;
        self.empty_confirmed = false;
        cx.notify();

        let connection = self.connection.clone();
        let task = runtime::spawn(async move { connection.import_columns(&object).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                if this.columns_generation != generation {
                    return;
                }
                this.columns_loading = false;
                match result {
                    Ok(Ok(columns)) if columns.is_empty() => {
                        this.columns_error = Some("the table has no columns to write".into());
                        this.existing.clear();
                    }
                    Ok(Ok(columns)) => this.build_existing_rows(Some(columns), window, cx),
                    Ok(Err(error)) => {
                        this.columns_error = Some(crate::db::health::describe(&error));
                        this.existing.clear();
                    }
                    Err(_) => this.columns_error = Some("Cancelled".into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// One row per table column, auto-mapped onto the file's headers.
    /// `columns` is a fresh read of the table; `None` maps the same columns
    /// again because the file's headers changed.
    fn build_existing_rows(
        &mut self,
        columns: Option<Vec<TargetColumn>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let columns =
            columns.unwrap_or_else(|| self.existing.iter().map(|row| row.column.clone()).collect());
        if columns.is_empty() {
            return;
        }
        let headers = self.headers();
        let sources = mapping::auto_map(&columns, &headers, self.options.has_header);
        let items = source_items(&headers);
        self.existing = columns
            .into_iter()
            .zip(sources)
            .map(|(column, source)| {
                let selected = match source {
                    Source::Field(index) => FIRST_FIELD + index,
                    _ => LEAVE_OUT,
                };
                let source = choice(items.clone(), selected, true, window, cx);
                cx.subscribe(
                    &source,
                    |this, _, _: &SelectEvent<SearchableVec<SharedString>>, cx| {
                        this.outcome = None;
                        cx.notify();
                    },
                )
                .detach();
                let constant = cx.new(|cx| InputState::new(window, cx).placeholder("value"));
                cx.subscribe(&constant, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.outcome = None;
                        cx.notify();
                    }
                })
                .detach();
                ExistingRow {
                    column,
                    source,
                    constant,
                }
            })
            .collect();
    }

    /// Map every column again from the headers, dropping the user's picks.
    fn auto_map_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.build_existing_rows(None, window, cx);
        self.outcome = None;
        cx.notify();
    }

    /// One new column per field of the file, typed from the sample.
    fn build_new_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sample) = self.sample.as_ref() else {
            return;
        };
        let engine = self.connection.config.engine;
        let headers = sample.headers.clone();
        let inferred: Vec<Inferred> = (0..headers.len())
            .map(|field| {
                infer::infer(
                    engine,
                    sample
                        .rows
                        .iter()
                        .filter_map(|row| row.fields.get(field).map(String::as_str)),
                )
            })
            .collect();
        self.new_rows = headers
            .iter()
            .zip(inferred)
            .enumerate()
            .map(|(field, (header, inferred))| {
                let name = cx.new(|cx| InputState::new(window, cx).default_value(header.clone()));
                let type_name = cx.new(|cx| {
                    InputState::new(window, cx).default_value(inferred.type_name.clone())
                });
                for input in [&name, &type_name] {
                    cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.outcome = None;
                            cx.notify();
                        }
                    })
                    .detach();
                }
                NewRow {
                    field,
                    include: true,
                    key: false,
                    name,
                    type_name,
                    inferred,
                }
            })
            .collect();
    }

    // ---- The plan -----------------------------------------------------------

    /// The import as the dialog stands, or `None` while something it needs
    /// is still being read.
    fn plan(&self, cx: &gpui_kit::App) -> Option<TableImport> {
        self.sample.as_ref()?;
        let (table, columns) = match self.mode {
            Mode::Existing => {
                let object = self.selected_table(cx)?;
                if self.columns_loading || self.existing.is_empty() {
                    return None;
                }
                let columns = self
                    .existing
                    .iter()
                    .map(|row| {
                        let index = row
                            .source
                            .read(cx)
                            .selected_index(cx)
                            .map_or(LEAVE_OUT, |index| index.row);
                        let source = match index {
                            LEAVE_OUT => Source::Skip,
                            FIXED_VALUE => {
                                Source::Constant(row.constant.read(cx).value().to_string())
                            }
                            field => Source::Field(field - FIRST_FIELD),
                        };
                        (row.column.clone(), source)
                    })
                    .collect();
                (
                    TargetTable {
                        schema: object.schema,
                        name: object.name,
                        create: false,
                    },
                    columns,
                )
            }
            Mode::New => {
                let columns = self
                    .new_rows
                    .iter()
                    .filter(|row| row.include)
                    .map(|row| {
                        let name = row.name.read(cx).value().trim().to_string();
                        let type_name = row.type_name.read(cx).value().trim().to_string();
                        (
                            TargetColumn::new_column(&name, &type_name, row.key),
                            Source::Field(row.field),
                        )
                    })
                    .collect();
                (
                    TargetTable {
                        // A new Postgres table goes where an unqualified name
                        // would: the search path's first schema.
                        schema: None,
                        name: self.new_name.read(cx).value().trim().to_string(),
                        create: true,
                    },
                    columns,
                )
            }
        };
        Some(TableImport {
            path: self.path.clone(),
            csv: self.options,
            values: self.value_options(cx),
            table,
            columns,
            on_error: self.on_error,
            on_conflict: self.on_conflict,
            empty_first: self.empty_first,
        })
    }

    fn value_options(&self, cx: &gpui_kit::App) -> ValueOptions {
        let empty = self
            .empty
            .read(cx)
            .selected_index(cx)
            .and_then(|index| EmptyFields::ALL.get(index.row).copied())
            .unwrap_or_default();
        ValueOptions {
            empty,
            null_marker: self.null_marker.read(cx).value().to_string(),
            trim: self.trim,
        }
    }

    /// What stops a run, as problems the dialog lists: the plan's own, plus
    /// the dialog's (a new table's name already taken, emptying unconfirmed).
    fn problems(&self, plan: &TableImport) -> Vec<Problem> {
        let mut problems = plan.problems();
        if plan.table.create
            && self.tables.iter().any(|table| {
                table.name.eq_ignore_ascii_case(&plan.table.name) && table.schema.is_none()
            })
        {
            problems.push(Problem {
                column: None,
                message: format!("a table named {} already exists", plan.table.name),
            });
        }
        if plan.empty_first && !self.empty_confirmed {
            problems.push(Problem {
                column: None,
                message: "confirm that the table's existing rows are deleted first".into(),
            });
        }
        problems
    }

    /// Why nothing can start, in words: the connection, the file, or the
    /// target. `None` when a run can start.
    fn blocked_reason(&self, cx: &gpui_kit::App) -> Option<String> {
        if self.connection.config.safety.is_read_only() {
            return Some(format!(
                "this connection is {}, so importing would write to it",
                self.connection.config.safety.label().to_lowercase()
            ));
        }
        if let Some(error) = &self.sample_error {
            return Some(error.clone());
        }
        if self.sample.is_none() {
            return Some("reading the file…".into());
        }
        if self.mode == Mode::Existing {
            if self.tables.is_empty() {
                return Some("there are no tables to import into; choose New table".into());
            }
            if self.columns_loading {
                return Some("reading the table's columns…".into());
            }
            if let Some(error) = &self.columns_error {
                return Some(error.clone());
            }
        }
        let plan = self.plan(cx)?;
        self.problems(&plan)
            .first()
            .map(|problem| match problem.column {
                Some(index) => format!(
                    "{}: {}",
                    plan.columns
                        .get(index)
                        .map_or("", |(column, _)| column.name.as_str()),
                    problem.message
                ),
                None => problem.message.clone(),
            })
    }

    // ---- Running ------------------------------------------------------------

    fn start(&mut self, check: bool, cx: &mut Context<Self>) {
        if self.state != State::Ready || self.blocked_reason(cx).is_some() {
            return;
        }
        let Some(plan) = self.plan(cx) else {
            return;
        };
        let object = DatabaseObject {
            schema: plan.table.schema.clone(),
            name: plan.table.name.clone(),
            kind: ObjectKind::Table,
        };
        let connection = self.connection.clone();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let limit = check.then_some(CHECK_ROWS);
        let task =
            runtime::spawn(async move { connection.import_table(plan, limit, sender).await });

        self.abort = task.abort_handle();
        self.state = State::Running { check };
        self.progress = TableProgress::default();
        self.outcome = None;
        self.ticker.start();
        cx.notify();

        cx.spawn(async move |this, cx| {
            while let Some(update) = receiver.recv().await {
                this.update(cx, |this, cx| {
                    this.progress = update;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();

        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| this.finish(check, object, result, cx))
                .ok();
        })
        .detach();
    }

    fn finish(
        &mut self,
        check: bool,
        object: DatabaseObject,
        result: Result<anyhow::Result<TableSummary>, tokio::sync::oneshot::error::RecvError>,
        cx: &mut Context<Self>,
    ) {
        self.abort = None;
        let (summary, failure) = match result {
            Ok(Ok(summary)) => (Some(summary), None),
            Ok(Err(error)) => (None, Some(crate::db::health::describe(&error))),
            Err(_) => (None, Some("Cancelled".to_string())),
        };
        self.outcome = Some(Outcome {
            check,
            summary,
            failure,
        });
        if check {
            // Back to the form, with the check's findings in place.
            self.state = State::Ready;
        } else {
            self.state = State::Done;
            // Whatever the outcome, rows may have been written (a stopped or
            // cancelled run keeps its committed batches), so the table and
            // the sidebar are stale either way.
            cx.emit(CsvImportEvent::Finished(object));
        }
        cx.notify();
    }

    /// Stop the run in flight, the way `Cmd`/`Ctrl`+`.` does.
    pub(crate) fn cancel(&mut self, _cx: &mut Context<Self>) {
        if let Some(abort) = self.abort.take() {
            abort.abort();
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(CsvImportEvent::Dismissed);
    }

    /// `Escape`: close, or stop a run in flight.
    fn on_close(&mut self, _: &CloseCsvImport, _window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, State::Running { .. }) {
            self.cancel(cx);
            return;
        }
        self.close(cx);
    }

    /// The failed rows, as text for the clipboard.
    fn error_log(&self) -> String {
        let Some(summary) = self
            .outcome
            .as_ref()
            .and_then(|outcome| outcome.summary.as_ref())
        else {
            return String::new();
        };
        let mut text = format!("Import of {}\n{}\n", self.path.display(), summary.summary());
        for error in &summary.errors {
            text.push_str(&format!("line {}: {}\n", error.line, error.message));
        }
        if summary.dropped_errors > 0 {
            text.push_str(&format!(
                "…and {} more not listed.\n",
                summary.dropped_errors
            ));
        }
        text
    }

    fn copy_errors(&self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.error_log()));
    }

    /// Ask where to save the rejected rows, then write them as CSV with the
    /// file's own header and delimiter, ready to fix and import again.
    fn save_rejected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(summary) = self
            .outcome
            .as_ref()
            .and_then(|outcome| outcome.summary.clone())
        else {
            return;
        };
        let headers = if self.options.has_header {
            self.headers()
        } else {
            Vec::new()
        };
        let delimiter = self.options.delimiter;
        let listed = summary.errors.len() as u64;
        let dropped = summary.dropped_errors;
        let stem = self
            .file_name
            .split('.')
            .next()
            .unwrap_or("import")
            .to_string();
        let start = self
            .path
            .parent()
            .map(|parent| parent.join(format!("{stem}-rejected.csv")));
        let prompt = crate::ui::sql_file::prompt_for_save(
            start.as_deref(),
            &format!("{stem}-rejected"),
            "csv",
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let path = match prompt.await {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(error) => {
                    this.update(cx, |this, cx| {
                        this.set_save_note(crate::db::health::describe(&error), cx)
                    })
                    .ok();
                    return;
                }
            };
            let written = cx
                .background_spawn(async move {
                    let bytes = table::rejected_csv(&headers, &summary.errors, delimiter)?;
                    crate::db::store::write_restricted(&path, &bytes)?;
                    anyhow::Ok(path)
                })
                .await;
            this.update(cx, |this, cx| {
                let note = match written {
                    // Only the listed rows carry their fields; past that
                    // they were counted, so the file is not all of them.
                    Ok(path) if dropped > 0 => format!(
                        "Saved {} of the {} that failed to {} — the other {} are not in it, so fix the cause and import the original file again rather than this one alone",
                        table::rows(listed),
                        table::rows(listed + dropped),
                        path.display(),
                        table::rows(dropped),
                    ),
                    Ok(path) => format!("Saved the rejected rows to {}", path.display()),
                    Err(error) => format!("Error: {}", crate::db::health::describe(&error)),
                };
                this.set_save_note(note, cx);
            })
            .ok();
        })
        .detach();
    }

    fn set_save_note(&mut self, note: String, cx: &mut Context<Self>) {
        if let Some(Outcome {
            failure: None,
            summary: Some(summary),
            ..
        }) = self.outcome.as_mut()
        {
            summary.notes.push(note);
        }
        cx.notify();
    }
}

/// The source picker's entries: the two fixed ones, then each header.
fn source_items(headers: &[String]) -> Vec<SharedString> {
    let mut items = vec![
        SharedString::from("Leave out (default)"),
        SharedString::from("Fixed value…"),
    ];
    items.extend(
        headers
            .iter()
            .map(|header| SharedString::from(header.clone())),
    );
    items
}

/// A file name as a table name: lower case, with anything but letters,
/// digits, and `_` turned into `_`.
fn table_name(stem: &str) -> String {
    let name: String = stem
        .trim()
        .chars()
        .map(|character| {
            if character.is_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let name = name.trim_matches('_').to_string();
    if name.is_empty() {
        "imported".into()
    } else if name.starts_with(|character: char| character.is_ascii_digit()) {
        format!("t_{name}")
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_name_becomes_a_table_name() {
        assert_eq!(table_name("Sales Report 2024"), "sales_report_2024");
        assert_eq!(table_name("2024-q1"), "t_2024_q1");
        assert_eq!(table_name("---"), "imported");
    }
}
