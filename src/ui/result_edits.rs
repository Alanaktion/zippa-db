//! Writing a query tab's result back.
//!
//! A query tab's grid shows whatever the last run returned. When the driver
//! traces its columns to one table whose primary key is among them
//! ([`crate::db::result_edit`]), the grid takes edits exactly as a table
//! tab's does — typed cells, new rows, deletions, staged and marked the same
//! way — and this view turns them into `UPDATE`/`INSERT`/`DELETE` on Apply,
//! under the connection's safety mode: a read-only connection offers no
//! edits, Confirm Writes asks first, Staged waits for Apply, and Auto-Apply
//! writes a row when the selection leaves it. Columns that do not belong to
//! that table stay read-only, with a lock on their header and the reason in
//! its tooltip; a result that cannot be edited at all says why in one line
//! under the rows, rather than ignoring a double click.
//!
//! The writes go to the tab's own pinned connection
//! ([`PinnedConnection::write_rows`]), so rows read inside the tab's open
//! transaction are written inside it. The statement is never run again
//! afterwards — re-running the user's SQL is theirs to do — so what was
//! written is applied to the rows in hand, and the panel is handed the
//! updated result to keep.

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, EventEmitter, FocusHandle, Focusable, Task, Window, div};

use crate::db::query::{Cell, QueryResult, is_blob_type};
use crate::db::result_edit::{EditTarget, Editability};
use crate::db::row_write::{self, Assignment, KeyPart};
use crate::db::{PinnedConnection, qualified_name, quote_identifier, runtime, statement};
use crate::ui::busy::{ElapsedTicker, with_elapsed};
use crate::ui::data_grid::{DataGrid, GridEdit, Pasted, StagedRow};
use crate::ui::table_view::{
    ApplyEdits, CancelEdit, DeleteRows, DiscardEdits, EditCell, InsertRow, RestoreRows, SetNull,
    applied_summary, change_summary,
};

/// What the shown result allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditState {
    /// Nothing to say: no result, or one that is not a `SELECT`'s.
    None,
    /// The catalog is being asked.
    Checking,
    /// Shown, not written; the reason follows "Read-only: ".
    ReadOnly(String),
    /// Editable, written to this table.
    Editable(EditTarget),
}

/// A write built from the staged changes, run now or held for an answer.
#[derive(Debug, Clone)]
struct Write {
    statements: Vec<(String, Vec<Cell>)>,
    /// The staged cells it writes, as they were when it was built.
    written: Vec<StagedRow>,
    /// Result rows it deletes.
    deleted: Vec<usize>,
    /// How many rows it inserts.
    inserted: usize,
    summary: String,
    question: String,
}

pub(crate) enum ResultEditsEvent {
    /// A write landed: this is the shown result as the server now has it
    /// (inserted rows aside, which only a new run can show), for the panel
    /// to keep in place of the one it handed over.
    Rewritten(QueryResult),
    /// A write failed, and the line under the rows says so. The session
    /// raises it as a toast only when the tab is not in front.
    Failed(String),
}

impl EventEmitter<ResultEditsEvent> for ResultEdits {}

pub(crate) struct ResultEdits {
    grid: Entity<DataGrid>,
    /// The tab's connection the shown result was read on, which its writes
    /// go to. `None` for a result no run produced (a plan's rows).
    pinned: Option<PinnedConnection>,
    /// Which of `pinned`'s sessions the shown result was read on (carried
    /// by the result itself, since a tab's earlier results can outlive the
    /// session); a write is refused on any other
    /// ([`PinnedConnection::write_rows`]).
    read_on: u64,
    /// The shown result as last read or written, kept to address rows by
    /// their key and to hand the panel back once a write changes it.
    result: QueryResult,
    state: EditState,
    /// Counts results shown, so a catalog answer about an earlier one is
    /// dropped.
    shown: u64,
    committing: bool,
    /// The write out on the server, held so closing the tab stops it rather
    /// than leaving it to commit after the tab is gone.
    writing: Option<Task<()>>,
    /// Whether the tab has a run out that will replace this result: the
    /// grid takes no changes meanwhile, since they would be dropped with it.
    run_pending: bool,
    clock: ElapsedTicker,
    confirming: Option<Write>,
    notice: Option<String>,
    error: Option<String>,
}

impl ResultEdits {
    pub(crate) fn new(grid: Entity<DataGrid>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.subscribe_in(&grid, window, Self::on_grid_edit).detach();
        cx.subscribe_in(&grid, window, Self::on_grid_pasted)
            .detach();
        Self {
            grid,
            pinned: None,
            read_on: 0,
            result: QueryResult::default(),
            state: EditState::None,
            shown: 0,
            committing: false,
            writing: None,
            run_pending: false,
            clock: ElapsedTicker::default(),
            confirming: None,
            notice: None,
            error: None,
        }
    }

    /// What the shown result allows.
    #[cfg(test)]
    pub(crate) fn state(&self) -> &EditState {
        &self.state
    }

    /// The grid the result is shown in.
    #[cfg(test)]
    pub(crate) fn grid_for_test(&self) -> Entity<DataGrid> {
        self.grid.clone()
    }

    /// What the line under the rows says, when there is one.
    #[cfg(test)]
    pub(crate) fn notice_for_test(&self) -> (Option<String>, Option<String>) {
        (self.notice.clone(), self.error.clone())
    }

    /// Show `result` in the grid. `statement` is the SQL that produced it
    /// and `pinned` the connection it ran on; with both, and a `SELECT`
    /// behind it, the catalog is asked whether its rows can be written back.
    pub(crate) fn show(
        &mut self,
        result: QueryResult,
        statement: Option<String>,
        pinned: Option<PinnedConnection>,
        cx: &mut Context<Self>,
    ) {
        // A run still out keeps its hold: switching to another of the
        // tab's results meanwhile must not open a grid the run's rows will
        // replace. The run's end lifts it (`set_run_pending(false)`).
        self.shown += 1;
        self.writing = None;
        self.committing = false;
        self.confirming = None;
        self.notice = None;
        self.error = None;
        self.read_on = result.session;
        self.pinned = pinned;
        self.result = result.clone();
        self.grid.update(cx, |grid, cx| {
            grid.set_editable(false, cx);
            grid.set_result(result, cx);
        });

        let selects = statement.as_deref().is_some_and(|sql| {
            let engine = self
                .pinned
                .as_ref()
                .map(|pinned| pinned.connection().config.engine);
            engine.is_some_and(|engine| {
                matches!(
                    statement::leading_words(sql, 1, engine)
                        .first()
                        .map(String::as_str),
                    Some("SELECT" | "WITH")
                )
            })
        });
        let read_only_connection = self
            .pinned
            .as_ref()
            .is_some_and(|pinned| pinned.connection().config.safety.is_read_only());
        // A read-only connection says so in its own badge; a line under every
        // result repeating it would be noise.
        let (Some(sql), Some(pinned), true, false, false) = (
            statement,
            self.pinned.clone(),
            selects,
            self.result.columns.is_empty(),
            read_only_connection,
        ) else {
            self.state = EditState::None;
            cx.notify();
            return;
        };

        self.state = EditState::Checking;
        cx.notify();
        let shown = self.shown;
        let sources = self.result.sources.clone();
        let connection = pinned.connection().clone();
        let task = runtime::spawn(async move { connection.edit_target(&sql, &sources).await });
        cx.spawn(async move |this, cx| {
            let answer = task.await;
            this.update(cx, |this, cx| {
                if this.shown != shown {
                    return;
                }
                let answer = answer.unwrap_or_else(|_| {
                    Editability::ReadOnly("checking whether it can be edited was cancelled".into())
                });
                this.adopt(answer, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Let go of the shown result, as when the tab's run failed or its
    /// database changed.
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.shown += 1;
        self.writing = None;
        self.committing = false;
        self.state = EditState::None;
        self.pinned = None;
        self.result = QueryResult::default();
        self.confirming = None;
        self.notice = None;
        self.error = None;
        self.grid.update(cx, |grid, cx| {
            grid.set_editable(false, cx);
            grid.clear(cx);
        });
        cx.notify();
    }

    /// Whether the grid holds changes nobody has written or discarded.
    pub(crate) fn has_staged(&self, cx: &App) -> bool {
        self.grid.read(cx).has_unsaved_edits(cx)
    }

    /// Take the catalog's answer: open the grid to edits, narrowed to what
    /// maps back, or say why not.
    fn adopt(&mut self, answer: Editability, cx: &mut Context<Self>) {
        self.state = match answer {
            Editability::Editable(target) => {
                // A run started since: the grid opens only if it fails and
                // this result stays.
                if !self.run_pending {
                    self.open_grid(&target, cx);
                }
                EditState::Editable(target)
            }
            Editability::ReadOnly(reason) => EditState::ReadOnly(reason),
        };
        cx.notify();
    }

    fn open_grid(&mut self, target: &EditTarget, cx: &mut Context<Self>) {
        let read_only: HashMap<usize, String> = target.read_only.iter().cloned().collect();
        let rows = target.rows;
        self.grid.update(cx, |grid, cx| {
            grid.set_editable(true, cx);
            grid.set_edit_scope(rows, read_only, cx);
        });
    }

    /// The tab started a run that will replace this result (`true`), or
    /// the run ended without one (`false`). Meanwhile the grid takes no
    /// changes — it has none staged, or the run would have been refused —
    /// so nothing typed into it is dropped when the new rows land.
    pub(crate) fn set_run_pending(&mut self, pending: bool, cx: &mut Context<Self>) {
        if self.run_pending == pending {
            return;
        }
        self.run_pending = pending;
        if let Some(target) = self.target().cloned() {
            if pending {
                self.grid.update(cx, |grid, cx| grid.set_held(true, cx));
            } else if !self.committing {
                self.open_grid(&target, cx);
            }
        }
        cx.notify();
    }

    /// Stop a write that is out, as the tab closes: the server is asked to
    /// stop the statement, and the connection is closed, rolling the
    /// write's transaction back.
    pub(crate) fn abort_write(&mut self, cx: &mut Context<Self>) {
        if self.writing.take().is_some() {
            if let Some(pinned) = self.pinned.as_ref().filter(|pin| pin.is_busy()) {
                pinned.cancel();
            }
            self.committing = false;
            cx.notify();
        }
    }

    fn target(&self) -> Option<&EditTarget> {
        match &self.state {
            EditState::Editable(target) => Some(target),
            _ => None,
        }
    }

    fn on_grid_edit(
        &mut self,
        _: &Entity<DataGrid>,
        event: &GridEdit,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            GridEdit::RowLeft { row } => {
                let auto = self
                    .pinned
                    .as_ref()
                    .is_some_and(|pinned| pinned.connection().config.safety.auto_applies());
                if auto {
                    self.commit_rows(Some(&[*row]), cx);
                }
            }
            GridEdit::Restored => {
                if self.confirming.take().is_some() {
                    self.notice = Some("Not written: the staged changes moved".into());
                }
            }
            GridEdit::Staged => {
                if self.has_staged(cx) {
                    self.notice = None;
                }
            }
            GridEdit::RowFocused(_) => {}
        }
        cx.notify();
    }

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

    /// Write every staged change.
    pub(crate) fn commit(&mut self, cx: &mut Context<Self>) {
        self.commit_rows(None, cx);
    }

    /// Write the staged changes, or only the edits on `rows` when given.
    fn commit_rows(&mut self, rows: Option<&[usize]>, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.grid.update(cx, |grid, cx| grid.commit_editor(cx));
        let Some(target) = self.target().cloned() else {
            return;
        };
        let Some(engine) = self
            .pinned
            .as_ref()
            .map(|pinned| pinned.connection().config.engine)
        else {
            return;
        };

        let grid = self.grid.read(cx);
        let deleted: Vec<usize> = match rows {
            None => grid.deletions(cx),
            Some(_) => Vec::new(),
        };
        let staged: Vec<StagedRow> = grid
            .staged(cx)
            .into_iter()
            .filter(|staged| rows.is_none_or(|rows| rows.contains(&staged.row)))
            .filter(|staged| !deleted.contains(&staged.row))
            .collect();
        let drafts = match rows {
            None => grid.drafts(cx),
            Some(_) => Vec::new(),
        };
        if staged.is_empty() && drafts.is_empty() && deleted.is_empty() {
            return;
        }

        // sqlx leaves SQLite's `main` off a column's table; written bare,
        // a `temp` table of the same name on the tab's connection would
        // take the write instead.
        let schema = match (&target.schema, engine) {
            (None, crate::db::Engine::Sqlite) => Some("main"),
            (schema, _) => schema.as_deref(),
        };
        let table = qualified_name(schema, &target.table, engine);
        let mut statements = Vec::new();
        for row in &staged {
            let key = self.key_for(&target, row.row, engine);
            let set = self.assignments(&target, &row.cells);
            match key.and_then(|key| row_write::update(engine, &table, &set, &key)) {
                Some(statement) => statements.push(statement),
                None => return self.refuse("a row's key is NULL, so it cannot be written", cx),
            }
        }
        let mut inserted = 0;
        for draft in &drafts {
            let cells = self.assignments(&target, draft);
            if let Some(statement) = row_write::insert(engine, &table, &cells) {
                inserted += 1;
                statements.push(statement);
            }
        }
        for row in &deleted {
            let key = self.key_for(&target, *row, engine);
            match key.and_then(|key| row_write::delete(engine, &table, &key)) {
                Some(statement) => statements.push(statement),
                None => return self.refuse("a row's key is NULL, so it cannot be deleted", cx),
            }
        }
        if statements.is_empty() {
            return self.refuse("the new row is empty, so there was nothing to write", cx);
        }

        let edited = staged.len();
        let write = Write {
            statements,
            written: staged,
            summary: applied_summary(edited, inserted, deleted.len()),
            question: change_summary(edited, inserted, deleted.len()),
            deleted,
            inserted,
        };

        let confirms = self
            .pinned
            .as_ref()
            .is_some_and(|pinned| pinned.connection().config.safety.confirms_writes());
        if confirms {
            self.error = None;
            self.notice = None;
            self.confirming = Some(write);
            cx.notify();
            return;
        }
        self.run_write(write, cx);
    }

    fn refuse(&mut self, reason: &str, cx: &mut Context<Self>) {
        self.error = Some(reason.to_string());
        cx.notify();
    }

    /// What addresses result row `row`: its key columns as the server last
    /// had them. `None` when a key value is NULL — an outer join's empty
    /// side — since `= NULL` matches nothing.
    fn key_for(
        &self,
        target: &EditTarget,
        row: usize,
        engine: crate::db::Engine,
    ) -> Option<Vec<KeyPart>> {
        let loaded = self.result.rows.get(row)?;
        target
            .key
            .iter()
            .map(|&index| {
                let column = target.columns.get(index)?.as_deref()?;
                Some(KeyPart {
                    left: quote_identifier(column, engine),
                    type_name: self
                        .result
                        .column_types
                        .get(index)
                        .cloned()
                        .unwrap_or_default(),
                    value: loaded.get(index)?.clone()?,
                })
            })
            .collect()
    }

    /// The staged cells as the target table's columns. A cell in a column
    /// that does not map back cannot have been staged, and is left out.
    fn assignments(&self, target: &EditTarget, cells: &[(usize, Cell)]) -> Vec<Assignment> {
        cells
            .iter()
            .filter_map(|(index, value)| {
                Some(Assignment {
                    column: target.columns.get(*index)?.clone()?,
                    type_name: self
                        .result
                        .column_types
                        .get(*index)
                        .cloned()
                        .unwrap_or_default(),
                    value: value.clone(),
                })
            })
            .collect()
    }

    fn run_write(&mut self, write: Write, cx: &mut Context<Self>) {
        let Some(pinned) = self.pinned.clone() else {
            return;
        };
        self.committing = true;
        self.clock.start();
        self.error = None;
        self.notice = None;
        // Nothing may change under the write: what it lands is put back
        // into these overlays, and a change made meanwhile would be lost.
        self.grid.update(cx, |grid, cx| grid.set_held(true, cx));
        cx.notify();

        let statements = write.statements.clone();
        let read_on = self.read_on;
        let shown = self.shown;
        let task = runtime::spawn(async move { pinned.write_rows(statements, read_on).await })
            .abort_on_drop();
        self.writing = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.committing = false;
                this.writing = None;
                // A new run replaced the rows while the write was out: it
                // landed on the server all the same, but these are not the
                // rows it was about.
                if this.shown != shown {
                    cx.notify();
                    return;
                }
                if let Some(target) = this.target().cloned()
                    && !this.run_pending
                {
                    this.open_grid(&target, cx);
                }
                match result {
                    Ok(Ok(())) => this.settle(write, cx),
                    Ok(Err(error)) => {
                        let message = crate::db::health::describe(&error);
                        this.error = Some(message.clone());
                        cx.emit(ResultEditsEvent::Failed(message));
                    }
                    Err(_) => this.error = Some("the write was cancelled".into()),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Put what a write did into the rows in hand.
    fn settle(&mut self, write: Write, cx: &mut Context<Self>) {
        let Some(target) = self.target().cloned() else {
            return;
        };

        // A row of the table can show up more than once in a join: every
        // row carrying the same key gets the written values, not only the
        // one typed into.
        let mut applied: Vec<StagedRow> = Vec::new();
        let mut blob = false;
        let types = self.result.column_types.clone();
        for staged in &write.written {
            let key = key_values(&self.result, &target, staged.row);
            for (row, cells) in self.result.rows.iter_mut().enumerate() {
                if row != staged.row && (key.is_none() || key_values_of(cells, &target) != key) {
                    continue;
                }
                for (col, value) in &staged.cells {
                    let blob_column = types.get(*col).is_some_and(|name| is_blob_type(name));
                    if let Some(cell) = cells.get_mut(*col) {
                        // The staged value of a blob is the dialog's hex; the
                        // grid shows a blob by its size.
                        *cell = match (blob_column, value) {
                            (true, Some(hex)) => {
                                blob = true;
                                Some(format!("<{} bytes>", hex.len() / 2))
                            }
                            _ => value.clone(),
                        };
                    }
                }
                applied.push(StagedRow {
                    row,
                    cells: staged.cells.clone(),
                });
            }
        }

        let mut deleted = write.deleted.clone();
        deleted.sort_unstable();
        for row in deleted.iter().rev() {
            if *row < self.result.rows.len() {
                self.result.rows.remove(*row);
            }
        }

        if deleted.is_empty() && write.inserted == 0 && !blob {
            self.grid
                .update(cx, |grid, cx| grid.apply_staged(&applied, cx));
        } else {
            // Rows came or went, so the grid takes the rows afresh; what was
            // staged after the write was built goes with the old ones.
            let result = self.result.clone();
            self.grid.update(cx, |grid, cx| grid.set_result(result, cx));
            self.open_grid(&target, cx);
        }

        self.notice = Some(match write.inserted {
            0 => write.summary,
            1 => format!("{}; run the query again to see the new row", write.summary),
            _ => format!("{}; run the query again to see the new rows", write.summary),
        });
        cx.emit(ResultEditsEvent::Rewritten(self.result.clone()));
    }

    /// Run the write that is waiting to be confirmed.
    fn confirm_write(&mut self, cx: &mut Context<Self>) {
        if let Some(write) = self.confirming.take() {
            self.run_write(write, cx);
        }
    }

    /// Drop the write that is waiting; the edits stay staged.
    fn cancel_write(&mut self, cx: &mut Context<Self>) {
        if self.confirming.take().is_some() {
            self.notice = Some("Not written".into());
            cx.notify();
        }
    }

    /// Throw every staged change away. Undo brings it back.
    pub(crate) fn discard(&mut self, cx: &mut Context<Self>) {
        // What a write that is out lands is put back over these overlays.
        if self.committing {
            return;
        }
        self.grid.update(cx, |grid, cx| grid.discard(cx));
        self.confirming = None;
        self.notice = None;
        self.error = None;
        cx.notify();
    }

    fn insert_row(&mut self, cx: &mut Context<Self>) {
        if self.target().is_none() {
            return;
        }
        self.notice = None;
        self.grid.update(cx, |grid, cx| grid.add_draft(cx));
    }

    fn on_apply_edits(&mut self, _: &ApplyEdits, _: &mut Window, cx: &mut Context<Self>) {
        self.commit(cx);
    }

    fn on_discard_edits(&mut self, _: &DiscardEdits, _: &mut Window, cx: &mut Context<Self>) {
        self.discard(cx);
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

    fn on_insert_row(&mut self, _: &InsertRow, _: &mut Window, cx: &mut Context<Self>) {
        self.insert_row(cx);
    }

    fn on_delete_rows(&mut self, _: &DeleteRows, _: &mut Window, cx: &mut Context<Self>) {
        if !self.committing {
            self.grid.update(cx, |grid, cx| grid.delete_selected(cx));
        }
    }

    fn on_restore_rows(&mut self, _: &RestoreRows, _: &mut Window, cx: &mut Context<Self>) {
        if !self.committing {
            self.grid.update(cx, |grid, cx| grid.restore_selected(cx));
        }
    }

    /// The line under the rows, when there is something to say.
    fn render_bar(
        &mut self,
        elapsed: Option<std::time::Duration>,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let muted = cx.theme().muted_foreground;
        let line = || {
            h_flex()
                .flex_none()
                .px_3()
                .py_1()
                .gap_2()
                .justify_between()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().status_bar)
                .text_xs()
        };

        let target = match &self.state {
            EditState::None | EditState::Checking => return None,
            EditState::ReadOnly(reason) => {
                return Some(
                    line()
                        .justify_start()
                        .child(Icon::new(IconName::Lock).xsmall().text_color(muted))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(muted)
                                .child(format!("Read-only: {reason}")),
                        )
                        .into_any_element(),
                );
            }
            EditState::Editable(target) => target.clone(),
        };

        if let Some(write) = &self.confirming {
            let question = format!("Apply {} to {}?", write.question, target.display_table());
            return Some(
                line()
                    .bg(cx.theme().secondary)
                    .child(div().text_color(cx.theme().warning).child(question))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("cancel-result-write")
                                    .ghost()
                                    .xsmall()
                                    .label("Cancel")
                                    .tooltip("Leave the changes as they are")
                                    .on_click(
                                        cx.listener(|this, _, _window, cx| this.cancel_write(cx)),
                                    ),
                            )
                            .child(
                                Button::new("confirm-result-write")
                                    .primary()
                                    .xsmall()
                                    .label("Apply")
                                    .tooltip("Write the changes to the server")
                                    .on_click(
                                        cx.listener(|this, _, _window, cx| this.confirm_write(cx)),
                                    ),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let (edited, inserted, deleted) = self.grid.read(cx).pending_counts(cx);
        let pending = edited + inserted + deleted;
        let (message, color) = match (&self.error, self.committing) {
            (Some(error), _) => (format!("Error: {error}"), cx.theme().danger),
            (None, true) => (with_elapsed("Writing…", elapsed), muted),
            (None, false) if pending > 0 => (
                format!(
                    "{} for {}",
                    change_summary(edited, inserted, deleted),
                    target.display_table()
                ),
                cx.theme().warning,
            ),
            (None, false) => match &self.notice {
                Some(notice) => (notice.clone(), muted),
                None => (
                    format!(
                        "Editable: changes are written to {}",
                        target.display_table()
                    ),
                    muted,
                ),
            },
        };

        let error = self.error.clone();
        Some(
            line()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .when(error.is_none(), |this| {
                            this.child(Icon::new(IconName::Pencil).xsmall().text_color(muted))
                        })
                        .child(div().min_w_0().truncate().text_color(color).child(message))
                        .when_some(error, |this, error| {
                            this.child(crate::ui::copy_error_button(
                                "copy-result-write-error",
                                error,
                            ))
                        }),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .when(target.rows, |this| {
                            this.child(
                                Button::new("result-add-row")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .accessibility_label("Add row")
                                    .tooltip_with_action("Add row", &InsertRow, Some("ResultEdits"))
                                    .disabled(self.committing)
                                    .on_click(
                                        cx.listener(|this, _, _window, cx| this.insert_row(cx)),
                                    ),
                            )
                        })
                        .child(
                            Button::new("result-discard")
                                .ghost()
                                .xsmall()
                                .label("Discard")
                                .tooltip_with_action(
                                    "Discard the staged changes",
                                    &DiscardEdits,
                                    Some("ResultEdits"),
                                )
                                .disabled(pending == 0 || self.committing)
                                .on_click(cx.listener(|this, _, _window, cx| this.discard(cx))),
                        )
                        .child(
                            Button::new("result-apply")
                                .primary()
                                .xsmall()
                                .label("Apply")
                                .tooltip_with_action(
                                    "Write the staged changes",
                                    &ApplyEdits,
                                    Some("ResultEdits"),
                                )
                                .disabled(pending == 0 || self.committing)
                                .on_click(cx.listener(|this, _, _window, cx| this.commit(cx))),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// The key values of result row `row`, when the target's key is all there.
fn key_values(result: &QueryResult, target: &EditTarget, row: usize) -> Option<Vec<String>> {
    key_values_of(result.rows.get(row)?, target)
}

fn key_values_of(cells: &[Cell], target: &EditTarget) -> Option<Vec<String>> {
    target
        .key
        .iter()
        .map(|&index| cells.get(index).cloned().flatten())
        .collect()
}

impl Focusable for ResultEdits {
    /// The rows hold the keyboard, as in a table tab.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.grid.read(cx).focus_handle(cx)
    }
}

impl Render for ResultEdits {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let elapsed = self.clock.track(self.committing, cx);
        let bar = self.render_bar(elapsed, cx);
        v_flex()
            .size_full()
            .key_context("ResultEdits")
            .on_action(cx.listener(Self::on_apply_edits))
            .on_action(cx.listener(Self::on_discard_edits))
            .on_action(cx.listener(Self::on_edit_cell))
            .on_action(cx.listener(Self::on_set_null))
            .on_action(cx.listener(Self::on_cancel_edit))
            .on_action(cx.listener(Self::on_insert_row))
            .on_action(cx.listener(Self::on_delete_rows))
            .on_action(cx.listener(Self::on_restore_rows))
            .child(div().flex_1().min_h_0().child(self.grid.clone()))
            .children(bar)
    }
}
