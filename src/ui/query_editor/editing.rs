//! The editing commands bound in the editor that `gpui-kit` has no equal of:
//! formatting, comment toggling (the kit's own knows the language `sql`, not
//! the per-engine names in [`crate::ui::sql_highlight`]), copying and cutting
//! the caret's line, and a few caret moves. Each one reads the buffer, hands
//! it to a pure function in [`super::text`], and writes back what that
//! returns. Moving, duplicating, and deleting lines and adding occurrences to
//! the selection are the kit's, bound to our keys in [`crate::keymap`].

use gpui_kit::component::input::DeleteLine;
use gpui_kit::{ClipboardItem, Context, Window};

use super::text::{
    changed_range, format_sql, line_clip_text, previous_occurrence, select_line_range,
    smart_home_offset, toggle_comments,
};
use super::{
    CopyLine, CutLine, FormatQuery, QueryEditor, SelectLine, SelectPreviousOccurrence, SmartHome,
    ToggleComment,
};
use crate::db::Engine;

impl QueryEditor {
    /// Pretty-print the selection, or the whole buffer when nothing is
    /// selected. A no-op when there is nothing to format, so the buffer —
    /// and the undo stack — is left alone.
    pub(super) fn format_query(
        &mut self,
        _: &FormatQuery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialect = match self.engine {
            Engine::Postgres => sqlformat::Dialect::PostgreSql,
            Engine::MySql | Engine::Sqlite => sqlformat::Dialect::Generic,
        };
        self.edit_buffer(
            |text, selected| format_sql(text, selected, dialect),
            window,
            cx,
        );
    }

    /// Comment out the lines the selection touches, or the caret's line, and
    /// run it again to take the comments back off.
    pub(super) fn toggle_comment(
        &mut self,
        _: &ToggleComment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_buffer(toggle_comments, window, cx);
    }

    /// Run a pure text edit over the buffer: the shared shape of formatting
    /// and comment toggling. Only the part that changed is replaced, as one
    /// undo step, so the folds elsewhere stay as they are.
    fn edit_buffer(
        &mut self,
        edit: impl FnOnce(&str, std::ops::Range<usize>) -> Option<(String, std::ops::Range<usize>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (old, selected, scroll) = {
            let state = self.state.read(cx);
            (
                state.value().to_string(),
                state.selected_range(),
                state.scroll_offset(),
            )
        };
        let Some((new, selected)) = edit(&old, selected) else {
            return;
        };
        let (range, replacement) = changed_range(&old, &new);
        self.state.update(cx, |state, cx| {
            state.replace_ranges([(range, replacement)], window, cx);
            // Selecting scrolls to the selection's end, which for a formatted
            // buffer is its last line, so the view is put back.
            state.set_selected_range(selected, cx);
            state.set_scroll_offset(scroll, cx);
        });
    }

    /// Copy the line of each caret, the way ⌘C behaves in VS Code and Zed.
    /// With something selected, the key goes on to the editor's own copy,
    /// which takes every selection.
    pub(super) fn copy_line(&mut self, _: &CopyLine, _window: &mut Window, cx: &mut Context<Self>) {
        match self.caret_lines(cx) {
            Some(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            None => cx.propagate(),
        }
    }

    /// Cut the line of each caret; a selection goes to the editor's own cut.
    pub(super) fn cut_line(&mut self, _: &CutLine, window: &mut Window, cx: &mut Context<Self>) {
        match self.caret_lines(cx) {
            Some(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                window.dispatch_action(Box::new(DeleteLine), cx);
            }
            None => cx.propagate(),
        }
    }

    /// The lines the carets are on, each once and with what is folded into
    /// them, or `None` when anything is selected.
    fn caret_lines(&self, cx: &Context<Self>) -> Option<String> {
        let state = self.state.read(cx);
        let selections = state.selections();
        if selections.iter().any(|(range, _)| !range.is_empty()) {
            return None;
        }
        let carets = selections.into_iter().map(|(range, _)| range.start);
        let folds: Vec<_> = state
            .display_map()
            .folded_ranges()
            .iter()
            .map(|fold| (fold.start_line, fold.end_line))
            .collect();
        Some(line_clip_text(&state.value(), carets, &folds))
    }

    /// Select the word under the caret, or move the selection to the previous
    /// occurrence of the selected text, wrapping around the buffer.
    pub(super) fn select_previous_occurrence(
        &mut self,
        _: &SelectPreviousOccurrence,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, selected) = {
            let state = self.state.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        if let Some(range) = previous_occurrence(&text, selected) {
            self.state
                .update(cx, |state, cx| state.set_selected_range(range, cx));
        }
    }

    /// Select the touched lines whole, newlines included; pressing again
    /// extends through the next line.
    pub(super) fn select_line(
        &mut self,
        _: &SelectLine,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, selected) = {
            let state = self.state.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        let range = select_line_range(&text, selected);
        self.state
            .update(cx, |state, cx| state.set_selected_range(range, cx));
    }

    /// Home, or ⌘◀ on macOS: the first non-blank character first, then the
    /// line's start.
    pub(super) fn smart_home(
        &mut self,
        _: &SmartHome,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, caret) = {
            let state = self.state.read(cx);
            (state.value().to_string(), state.cursor())
        };
        let target = smart_home_offset(&text, caret);
        self.state
            .update(cx, |state, cx| state.set_selected_range(target..target, cx));
    }
}
