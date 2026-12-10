//! Test reach-ins for the Import CSV dialog.

use gpui_kit::{Context, Window};

use super::{CsvImportView, Mode, State};
use crate::db::OnError;
use crate::db::import::mapping::{OnConflict, TableImport};
use crate::db::import::table::TableSummary;

impl CsvImportView {
    pub(crate) fn plan_for_test(&self, cx: &gpui_kit::App) -> Option<TableImport> {
        self.plan(cx)
    }

    pub(crate) fn blocked_reason_for_test(&self, cx: &gpui_kit::App) -> Option<String> {
        self.blocked_reason(cx)
    }

    pub(crate) fn is_ready_for_test(&self) -> bool {
        self.state == State::Ready
    }

    pub(crate) fn is_done_for_test(&self) -> bool {
        self.state == State::Done
    }

    pub(crate) fn summary_for_test(&self) -> Option<TableSummary> {
        self.outcome
            .as_ref()
            .and_then(|outcome| outcome.summary.clone())
    }

    pub(crate) fn failure_for_test(&self) -> Option<String> {
        self.outcome
            .as_ref()
            .and_then(|outcome| outcome.failure.clone())
    }

    pub(crate) fn is_new_table_for_test(&self) -> bool {
        self.mode == Mode::New
    }

    pub(crate) fn set_on_error_for_test(&mut self, policy: OnError, cx: &mut Context<Self>) {
        self.on_error = policy;
        cx.notify();
    }

    pub(crate) fn set_on_conflict_for_test(
        &mut self,
        conflict: OnConflict,
        cx: &mut Context<Self>,
    ) {
        self.on_conflict = conflict;
        cx.notify();
    }

    pub(crate) fn set_empty_first_for_test(
        &mut self,
        empty: bool,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        self.empty_first = empty;
        self.empty_confirmed = confirmed;
        cx.notify();
    }

    /// Pick table `index` in the target picker, as choosing it there does.
    pub(crate) fn pick_table_for_test(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.table.update(cx, |select, cx| {
            select.set_selected_index(Some(gpui_kit::component::IndexPath::new(index)), window, cx)
        });
        self.load_columns(window, cx);
    }

    /// Pick entry `index` of a column's source picker: 0 leaves it out, 1
    /// is a fixed value, 2 onwards the file's fields.
    pub(crate) fn set_source_for_test(
        &mut self,
        column: usize,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = self.existing.get(column) {
            row.source.update(cx, |select, cx| {
                select.set_selected_index(
                    Some(gpui_kit::component::IndexPath::new(index)),
                    window,
                    cx,
                )
            });
        }
        cx.notify();
    }

    pub(crate) fn set_new_column_for_test(
        &mut self,
        field: usize,
        include: bool,
        key: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = self.new_rows.get_mut(field) {
            row.include = include;
            row.key = key;
        }
        cx.notify();
    }

    pub(crate) fn new_type_for_test(&self, field: usize, cx: &gpui_kit::App) -> Option<String> {
        self.new_rows
            .get(field)
            .map(|row| row.type_name.read(cx).value().to_string())
    }

    pub(crate) fn start_for_test(&mut self, check: bool, cx: &mut Context<Self>) {
        self.start(check, cx);
    }
}
