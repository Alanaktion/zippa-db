//! The keyboard shortcut reference (`Ctrl+/`).
//!
//! A dialog over the window listing every binding in `keymap.rs`, grouped by
//! what it acts on. The list is written out here rather than read back from
//! GPUI's keymap: the keymap knows contexts, not descriptions, and a reader
//! wants "Close the active tab" more than `CloseTab`. Keep it in step with
//! `keymap.rs` when a binding is added.

use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::{WindowExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Keystroke, OperatingSystem, Window, actions, div, px};

actions!(zippa_db, [ShowShortcuts]);

const WIDTH: f32 = 620.;
const HEIGHT: f32 = 520.;

struct Group {
    title: &'static str,
    /// What it does, and the keystrokes that do it, in the keymap's syntax.
    rows: &'static [(&'static str, &'static [&'static str])],
}

const GROUPS: &[Group] = &[
    Group {
        title: "General",
        rows: &[
            ("Show this list", &["ctrl-/"]),
            ("Quick switcher", &["secondary-k"]),
            ("Search the schema", &["secondary-shift-o"]),
            ("Show or hide the sidebar", &["secondary-b"]),
            ("Settings", &["secondary-,"]),
            ("Zoom in", &["secondary-="]),
            ("Zoom out", &["secondary--"]),
            ("Actual size", &["secondary-0"]),
            ("Copy diagnostics", &["secondary-shift-/"]),
            (
                "Close the settings window",
                &["secondary-w", "alt-f4", "escape"],
            ),
        ],
    },
    Group {
        title: "Connections",
        rows: &[
            ("New connection (or another tab)", &["secondary-n"]),
            ("Close the active connection", &["secondary-shift-w"]),
            ("Next connection", &["secondary-shift-]"]),
            ("Previous connection", &["secondary-shift-["]),
            ("Move the connection tab left", &["ctrl-shift-pageup"]),
            ("Move the connection tab right", &["ctrl-shift-pagedown"]),
            ("Connect from the connection editor", &["secondary-enter"]),
        ],
    },
    Group {
        title: "Tabs",
        rows: &[
            ("New query tab", &["secondary-t"]),
            ("Close the active tab", &["secondary-w"]),
            ("Next tab", &["ctrl-tab", "ctrl-pagedown"]),
            ("Previous tab", &["ctrl-shift-tab", "ctrl-pageup"]),
            ("Refresh the schema and the open table", &["secondary-r"]),
            ("Open the console of every statement sent", &["secondary-`"]),
            ("Open the query history", &["secondary-shift-h"]),
            ("Open the process list", &["secondary-shift-p"]),
            ("Open the server variables", &["secondary-shift-v"]),
            ("Open the query digest", &["secondary-shift-d"]),
            ("Open SQLite maintenance", &["secondary-shift-m"]),
        ],
    },
    Group {
        title: "Files",
        rows: &[
            ("Open a SQL file", &["secondary-o"]),
            ("Open a SQLite file (from the launcher)", &["secondary-o"]),
            ("Import a SQL dump", &["secondary-shift-i"]),
            ("Import a CSV file into a table", &["secondary-alt-i"]),
            ("Save the active tab", &["secondary-s"]),
            (
                "Save the active tab under a new name",
                &["secondary-shift-s"],
            ),
            (
                "Save to Saved Queries, updating the one the tab came from",
                &["secondary-alt-s"],
            ),
        ],
    },
    Group {
        title: "Running SQL",
        rows: &[
            (
                "Run the selection, or the statement at the caret",
                &["secondary-enter"],
            ),
            (
                "Run every statement in the buffer, in one transaction",
                &["secondary-shift-enter"],
            ),
            (
                "Run every statement without a transaction, skipping errors",
                &["secondary-alt-shift-enter"],
            ),
            (
                "Show the statement's plan without running it",
                &["secondary-e"],
            ),
            (
                "Show the plan and run the statement for actual times",
                &["secondary-shift-e"],
            ),
            ("Stop a running query", &["secondary-."]),
            ("Go to where the last run failed", &["f8"]),
        ],
    },
    Group {
        title: "Editing SQL",
        rows: &[
            (
                "Comment out the selected lines, or the caret's line",
                &["secondary-/"],
            ),
            (
                "Format the selection, or the whole buffer",
                &["secondary-shift-f"],
            ),
            ("Copy the selection, or the caret's line", &["secondary-c"]),
            ("Cut the selection, or the caret's line", &["secondary-x"]),
            (
                "Delete the selected lines, or the caret's line",
                &["secondary-shift-k"],
            ),
            (
                "Move the selected lines up or down",
                &["alt-up", "alt-down"],
            ),
            (
                "Duplicate the selected lines above or below",
                &["alt-shift-up", "alt-shift-down"],
            ),
            ("Add the next occurrence to the selection", &["secondary-d"]),
            (
                "Select every occurrence of the selection",
                &["secondary-shift-l"],
            ),
            (
                "Move the selection to the previous occurrence",
                &["secondary-shift-d"],
            ),
            ("Select the caret's line", &["secondary-l"]),
            (
                "Go to the first non-blank character, then the line's start",
                &["home"],
            ),
        ],
    },
    Group {
        title: "Result grid",
        rows: &[
            ("Copy the selected cell or rows", &["secondary-c"]),
            ("Copy the rows with a header line", &["secondary-shift-c"]),
            ("Open the cell's value in a dialog", &["secondary-shift-v"]),
            ("Pick the focused row", &["space"]),
            ("Extend the picked rows", &["shift-up", "shift-down"]),
            ("Pick every row", &["secondary-a"]),
            ("Unpick every row", &["secondary-shift-a", "escape"]),
        ],
    },
    Group {
        title: "Editing a table",
        rows: &[
            ("Edit the selected cell", &["enter"]),
            (
                "Paste into the cells from the selected one",
                &["secondary-v"],
            ),
            ("Set the selected cell to NULL", &["secondary-shift-n"]),
            ("Add a row to fill in", &["secondary-shift-i"]),
            ("Mark rows for deletion", &["secondary-backspace"]),
            ("Take the deletion mark off", &["secondary-shift-backspace"]),
            ("Show the SQL for staged changes", &["secondary-alt-p"]),
            ("Apply staged changes", &["secondary-s"]),
            ("Discard staged changes", &["secondary-alt-z"]),
            ("Toggle the row panel", &["secondary-\\"]),
            ("Previous page", &["secondary-["]),
            ("Next page", &["secondary-]"]),
            ("First page", &["secondary-alt-["]),
            ("Last page", &["secondary-alt-]"]),
            ("Save the value dialog", &["secondary-enter"]),
            ("Cancel a cell edit or dismiss a dialog", &["escape"]),
        ],
    },
];

/// Show the shortcut list over the active window.
pub fn open(window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }

    // `secondary-` is spelled for whichever OS the app is running on.
    let os = cx.platform_info().os;
    window.open_dialog(cx, move |dialog, _window, _cx| {
        dialog
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .title("Keyboard shortcuts")
            .overlay_closable(true)
            .keyboard(true)
            .child(body(os))
    });
}

fn body(os: OperatingSystem) -> impl IntoElement {
    div().id("shortcuts").size_full().overflow_y_scroll().child(
        v_flex()
            .gap_4()
            .children(GROUPS.iter().map(|group| render_group(group, os))),
    )
}

fn render_group(group: &Group, os: OperatingSystem) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_sm()
                .font_weight(gpui_kit::FontWeight::BOLD)
                .child(group.title),
        )
        .children(group.rows.iter().map(|(what, keys)| row(what, keys, os)))
}

fn row(what: &'static str, keys: &'static [&'static str], os: OperatingSystem) -> impl IntoElement {
    h_flex()
        .justify_between()
        .gap_4()
        .text_sm()
        .child(div().child(what))
        .child(
            h_flex()
                .flex_none()
                .gap_1()
                .children(keys.iter().enumerate().flat_map(|(ix, keys)| {
                    let separator =
                        (ix > 0).then(|| div().text_xs().child("or").into_any_element());
                    let stroke = keystroke(keys, os);
                    separator
                        .into_iter()
                        .chain([Kbd::new(stroke).into_any_element()])
                })),
        )
}

/// A listed keystroke as the keyboard of `os` spells it.
fn keystroke(keys: &str, os: OperatingSystem) -> Keystroke {
    Keystroke::parse_with_os(keys, os)
        .unwrap_or_else(|_| panic!("bad keystroke {keys:?} in the shortcut list"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_keystroke_parses() {
        for os in [
            OperatingSystem::Mac,
            OperatingSystem::Linux,
            OperatingSystem::Windows,
        ] {
            for group in GROUPS {
                for (what, keys) in group.rows {
                    for keys in *keys {
                        assert!(
                            Keystroke::parse_with_os(keys, os).is_ok(),
                            "{what}: {keys:?} on {os:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn secondary_is_shown_as_each_platforms_own_key() {
        let mac = keystroke("secondary-k", OperatingSystem::Mac).modifiers;
        assert!(mac.platform && !mac.control);
        let linux = keystroke("secondary-k", OperatingSystem::Linux).modifiers;
        assert!(linux.control && !linux.platform);
    }
}
