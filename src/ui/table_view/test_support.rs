//! Test-only reach-ins, for `src/ui/tests/`.

use gpui_kit::component::table::ColumnSort;
use gpui_kit::{Context, Entity, Window};

use crate::db::RowKey;
use crate::ui::data_grid::DataGrid;
use crate::ui::filter_bar::FilterBar;

use super::{RowPanel, TableView};

impl TableView {
    pub(crate) fn page_for_test(&self) -> usize {
        self.page
    }

    pub(crate) fn limit_for_test(&self) -> usize {
        self.limit
    }

    /// Put the keyboard in the footer's limit box, as clicking it does.
    pub(crate) fn focus_limit_input_for_test(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.limit_input
            .update(cx, |input, cx| input.focus(window, cx));
    }

    /// What the footer's limit box shows, applied or not.
    pub(crate) fn limit_input_value_for_test(&self, cx: &gpui_kit::App) -> String {
        self.limit_input.read(cx).value().to_string()
    }

    pub(crate) fn go_for_test(&mut self, page: usize, cx: &mut Context<Self>) {
        self.go(page, cx);
    }

    pub(crate) fn sort_for_test(&mut self, column: &str, sort: ColumnSort, cx: &mut Context<Self>) {
        let sort = match sort {
            ColumnSort::Default => None,
            sort => Some((column.to_string(), sort)),
        };
        self.apply_sort(sort, cx);
    }

    pub(crate) fn pending_for_test(&self) -> bool {
        self.pending.is_some()
    }

    /// The statements waiting to be confirmed, as the panel shows them.
    pub(crate) fn confirming_for_test(&self) -> Option<String> {
        self.confirming.as_ref().map(|write| write.question.clone())
    }

    /// Throw every staged edit away, as answering Discard does.
    pub(crate) fn discard_for_test(&mut self, cx: &mut Context<Self>) {
        self.discard_now(cx);
    }

    /// The statements the SQL preview shows, when it is open.
    pub(crate) fn sql_preview_for_test(&self) -> Option<String> {
        self.show_sql.then(|| self.sql_preview_shown.clone())
    }

    pub(crate) fn row_key_for_test(&self) -> Option<RowKey> {
        self.row_key.clone()
    }

    pub(crate) fn is_editable_for_test(&self) -> bool {
        self.is_editable()
    }

    pub(crate) fn error_for_test(&self) -> Option<String> {
        self.error.clone()
    }

    pub(crate) fn notice_for_test(&self) -> Option<String> {
        self.notice.clone()
    }

    pub(crate) fn filters_for_test(&self) -> Entity<FilterBar> {
        self.filters.clone()
    }

    /// The search term as last applied.
    pub(crate) fn search_for_test(&self) -> String {
        self.search.clone()
    }

    /// Type a term into the search box and apply it, the way Enter does.
    pub(crate) fn set_search_for_test(
        &mut self,
        term: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_search_input_for_test(term, window, cx);
        self.apply_search(cx);
    }

    /// Put text in the search box without applying it, the way typing does.
    pub(crate) fn set_search_input_for_test(
        &mut self,
        term: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.search_input.clone();
        input.update(cx, |input, cx| {
            input.set_value(term.to_string(), window, cx);
        });
    }

    pub(crate) fn row_panel_for_test(&self) -> Entity<RowPanel> {
        self.row_panel.clone()
    }

    pub(crate) fn toggle_row_panel_for_test(&mut self, cx: &mut Context<Self>) {
        self.set_row_panel_visible(!self.row_panel_visible, cx);
    }

    pub(crate) fn row_panel_visible_for_test(&self) -> bool {
        self.row_panel_visible
    }

    pub(crate) fn grid_for_test(&self) -> Entity<DataGrid> {
        self.grid.clone()
    }

    /// Pretend a page of `rows` landed, with nothing yet known of the total.
    pub(crate) fn set_loaded_rows_for_test(&mut self, rows: usize) {
        self.loaded_rows = rows;
        self.forget_count();
    }

    /// What the footer says about where the page is.
    pub(crate) fn position_for_test(&self) -> String {
        super::footer::position_label(self.page, self.limit, self.loaded_rows, self.total)
    }

    pub(crate) fn total_for_test(&self) -> super::count::RowCount {
        self.total
    }

    pub(crate) fn set_limit_for_test(&mut self, limit: usize, cx: &mut Context<Self>) {
        self.set_limit(limit, cx);
    }

    pub(crate) fn loaded_rows_for_test(&self) -> usize {
        self.loaded_rows
    }

    pub(crate) fn can_page_for_test(&self) -> (bool, bool) {
        (self.has_previous(), self.has_next())
    }
}
