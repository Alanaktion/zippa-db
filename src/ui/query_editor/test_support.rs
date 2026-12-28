//! Reach-ins for the UI tests: setting the buffer and caret, and reading
//! what the editor would send or offer, without driving the window.

use gpui_kit::component::input::FoldRange;
use gpui_kit::{Context, Window};

use super::QueryEditor;

impl QueryEditor {
    /// Put the caret in the editor, as clicking it does.
    pub(crate) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.focus_handle(cx);
        handle.focus(window, cx);
    }

    /// Replace the buffer contents.
    pub(crate) fn set_sql(&self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.set_buffer(sql, window, cx);
    }

    /// Put the caret at a byte offset, the way clicking in the buffer does.
    pub(crate) fn set_cursor_for_test(&self, offset: usize, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, cx| state.set_selected_range(offset..offset, cx));
    }

    /// Select a range, the way dragging across the buffer does.
    pub(crate) fn select_for_test(&self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, cx| state.set_selected_range(range, cx));
    }

    /// Fold the lines `first..=last`, the way the gutter's arrow does, without
    /// waiting for the highlighter to find them.
    pub(crate) fn fold_for_test(&self, first: usize, last: usize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.apply_highlighter_fold_candidates(vec![FoldRange::new(first, last)], cx);
            assert!(state.set_folded(first, true, cx), "the lines do not fold");
        });
    }

    /// The labels the completion menu would offer with the caret where it is.
    pub(crate) fn completions_for_test(&self, cx: &gpui_kit::App) -> Vec<String> {
        let state = self.state.read(cx);
        self.completions
            .complete(state.text(), state.cursor())
            .map(|completions| completions.items.into_iter().map(|s| s.label).collect())
            .unwrap_or_default()
    }

    /// The statement a run would send, for a test to read.
    pub(crate) fn statement_for_test(&self, cx: &gpui_kit::App) -> Option<String> {
        self.statement(cx)
    }

    /// Whether the analyze button would be disabled, so a test can check the
    /// gate without reading button state out of the window.
    pub(crate) fn analyze_disabled_for_test(&self, cx: &gpui_kit::App) -> bool {
        self.running || self.statement_writes(cx) || !self.analyze_supported()
    }

    /// Where the caret is, as a byte offset.
    pub(crate) fn cursor_for_test(&self, cx: &gpui_kit::App) -> usize {
        self.state.read(cx).cursor()
    }

    /// The range of the marked error's underline, if any.
    pub(crate) fn error_marks_for_test(&self, cx: &gpui_kit::App) -> Vec<std::ops::Range<usize>> {
        self.state
            .read(cx)
            .diagnostics()
            .map(|set| set.iter().map(|entry| entry.range.clone()).collect())
            .unwrap_or_default()
    }
}
