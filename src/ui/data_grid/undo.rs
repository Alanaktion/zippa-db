//! Undo and redo for the staged changes: typed cells, rows being built, and
//! rows marked for deletion.
//!
//! The history is of snapshots, not of commands. Every path that changes
//! what is staged ends in [`DataGrid::note_staged`], which compares the
//! overlays with the last snapshot and, when they differ, keeps the old one
//! for undo — so a new way to stage something is undoable without knowing
//! this module exists, and a change that turned out to change nothing (an
//! editor closed on the value it opened with) leaves no step behind.
//!
//! Only what is staged is ever restored. Rows already written are the
//! server's, so the history is forgotten when a write lands, and whenever
//! new rows replace the ones the snapshots are about.

use std::collections::{HashMap, HashSet};

use gpui_kit::base::input::{Redo, Undo};
use gpui_kit::{App, Context, Window};

use crate::db::query::Cell;

use super::{DataGrid, GridEdit};

/// How many steps back undo reaches. A paste can stage thousands of cells,
/// so the history is bounded rather than kept for the life of the tab.
const MAX_STEPS: usize = 200;

/// How many bytes of staged text the steps may hold between them. Each step
/// is a whole copy, so one large value (a staged file is its bytes as hex)
/// would otherwise be kept once per step; the oldest steps go first, and
/// the last one is always kept so the latest change can be undone.
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Everything staged over a result, as one value to keep and put back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Overlay {
    edits: HashMap<(usize, usize), Cell>,
    drafts: Vec<HashMap<usize, Cell>>,
    deletions: HashSet<usize>,
    /// The staged text held, counted once when the snapshot is taken.
    bytes: usize,
}

impl Overlay {
    fn new(
        edits: HashMap<(usize, usize), Cell>,
        drafts: Vec<HashMap<usize, Cell>>,
        deletions: HashSet<usize>,
    ) -> Self {
        let text = |cell: &Cell| cell.as_ref().map_or(0, String::len);
        let bytes = edits.values().map(text).sum::<usize>()
            + drafts
                .iter()
                .flat_map(HashMap::values)
                .map(text)
                .sum::<usize>();
        Self {
            edits,
            drafts,
            deletions,
            bytes,
        }
    }
}

impl DataGrid {
    /// The staged changes moved: keep a step for undo if they really did,
    /// and tell the owner.
    pub(super) fn note_staged(&mut self, cx: &mut Context<Self>) {
        let now = self.overlay(cx);
        if now != self.recorded {
            let before = std::mem::replace(&mut self.recorded, now);
            self.undo.push(before);
            self.redo.clear();
            if self.undo.len() > MAX_STEPS {
                self.undo.remove(0);
            }
            let mut held: usize = self.undo.iter().map(|step| step.bytes).sum();
            while held > MAX_BYTES && self.undo.len() > 1 {
                held -= self.undo.remove(0).bytes;
            }
        }
        cx.emit(GridEdit::Staged);
    }

    /// Start the history over from what is staged now.
    pub(super) fn forget_history(&mut self, cx: &App) {
        self.undo.clear();
        self.redo.clear();
        self.recorded = self.overlay(cx);
    }

    /// Whether there is a step to undo.
    #[cfg(test)]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Whether there is a step to redo.
    #[cfg(test)]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Take the last staged change back. A cell still being typed into is
    /// folded in first, so it is the change undone.
    pub fn undo(&mut self, cx: &mut Context<Self>) {
        // A grid that takes no changes (read-only, or held while a write
        // is out) takes none from history either.
        if !self.is_writable(cx) {
            return;
        }
        self.commit_editor(cx);
        let Some(previous) = self.undo.pop() else {
            return;
        };
        let current = std::mem::replace(&mut self.recorded, previous.clone());
        self.redo.push(current);
        self.restore(previous, cx);
    }

    /// Put back the last change undo took away.
    pub fn redo(&mut self, cx: &mut Context<Self>) {
        // A grid that takes no changes (read-only, or held while a write
        // is out) takes none from history either.
        if !self.is_writable(cx) {
            return;
        }
        self.commit_editor(cx);
        // Typing into a cell after an undo starts a new line of history,
        // which `note_staged` marked by emptying the redo steps.
        let Some(next) = self.redo.pop() else {
            return;
        };
        let current = std::mem::replace(&mut self.recorded, next.clone());
        self.undo.push(current);
        self.restore(next, cx);
    }

    pub(super) fn on_undo(&mut self, _: &Undo, _window: &mut Window, cx: &mut Context<Self>) {
        self.undo(cx);
    }

    pub(super) fn on_redo(&mut self, _: &Redo, _window: &mut Window, cx: &mut Context<Self>) {
        self.redo(cx);
    }

    fn overlay(&self, cx: &App) -> Overlay {
        let delegate = self.table.read(cx).delegate();
        Overlay::new(
            delegate.edits.clone(),
            delegate.drafts.clone(),
            delegate.deletions.clone(),
        )
    }

    fn restore(&mut self, overlay: Overlay, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            let delegate = table.delegate_mut();
            delegate.edits = overlay.edits;
            delegate.drafts = overlay.drafts;
            delegate.deletions = overlay.deletions;
            delegate.editing = None;
            // Rows being built come and go with the step, so nothing picked
            // or focused may point past the rows that are left.
            let rows = delegate.rows();
            delegate.rows_selected.retain(|&row| row < rows);
            delegate.anchor = delegate.anchor.filter(|&row| row < rows);
            delegate.focused_row = delegate.focused_row.filter(|&row| row < rows);
            if table.selected_cell().is_some_and(|(row, _)| row >= rows) {
                table.clear_selection(cx);
            }
            // The table caches its row count, so it is rebuilt rather than
            // only redrawn.
            table.refresh(cx);
        });
        cx.emit(GridEdit::Restored);
        cx.emit(GridEdit::Staged);
    }
}
