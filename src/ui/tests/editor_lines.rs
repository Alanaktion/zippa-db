//! The line and occurrence commands in the query editor, through their keys:
//! most are the kit's own, so what is tested is that our keys reach them.

use super::*;

/// The buffer after pressing `keys` in one holding `sql`, the caret at
/// `cursor`.
fn after(cx: &mut TestAppContext, sql: &str, cursor: usize, keys: &[&str]) -> String {
    let (_database, handle) = session_with_objects(cx);
    prepare_editor(cx, handle, sql, cursor);
    for key in keys {
        press(cx, handle, key);
        cx.run_until_parked();
    }
    buffer(cx, handle)
}

fn copied(cx: &mut TestAppContext) -> Option<String> {
    cx.read_from_clipboard().and_then(|item| item.text())
}

#[gpui_kit::test]
fn alt_arrows_move_the_line(cx: &mut TestAppContext) {
    assert_eq!(after(cx, "a\nb\nc", 2, &["alt-up"]), "b\na\nc");
    assert_eq!(after(cx, "a\nb\nc", 2, &["alt-down"]), "a\nc\nb");
}

#[gpui_kit::test]
fn alt_shift_arrows_duplicate_the_line(cx: &mut TestAppContext) {
    // Typing after it shows which copy the caret went to.
    assert_eq!(after(cx, "a\nb", 0, &["alt-shift-up", "x"]), "xa\na\nb");
    assert_eq!(after(cx, "a\nb", 0, &["alt-shift-down", "x"]), "a\nxa\nb");
}

#[gpui_kit::test]
fn the_delete_key_takes_the_whole_line(cx: &mut TestAppContext) {
    assert_eq!(after(cx, "a\nb\nc", 2, &["secondary-shift-k"]), "a\nc");
}

#[gpui_kit::test]
fn the_next_occurrence_joins_the_selection(cx: &mut TestAppContext) {
    let sql = "foo, bar, foo, foo";
    assert_eq!(
        after(cx, sql, 1, &["secondary-d", "secondary-d", "x"]),
        "x, bar, x, foo"
    );
    assert_eq!(
        after(cx, sql, 1, &["secondary-shift-l", "x"]),
        "x, bar, x, x"
    );
}

#[gpui_kit::test]
fn cut_and_copy_take_the_line_or_every_selection(cx: &mut TestAppContext) {
    assert_eq!(after(cx, "a\nb\nc", 2, &["secondary-c"]), "a\nb\nc");
    assert_eq!(copied(cx).as_deref(), Some("b\n"));

    assert_eq!(after(cx, "a\nb\nc", 0, &["secondary-x"]), "b\nc");
    assert_eq!(copied(cx).as_deref(), Some("a\n"));

    let twice = ["secondary-d", "secondary-d", "secondary-x"];
    assert_eq!(after(cx, "foo bar foo", 1, &twice), " bar ");
    assert_eq!(copied(cx).as_deref(), Some("foo\nfoo"));
}

#[gpui_kit::test]
fn a_cut_line_comes_back_with_one_undo(cx: &mut TestAppContext) {
    let keys = ["secondary-x", "secondary-z"];
    assert_eq!(after(cx, "a\nb\nc", 2, &keys), "a\nb\nc");
    let keys = ["secondary-/", "secondary-z"];
    assert_eq!(after(cx, "a\nb\nc", 2, &keys), "a\nb\nc");
}
