//! The line and occurrence commands in the query editor, through their keys:
//! most are the kit's own, so what is tested is that our keys reach them.

use super::*;

#[gpui_kit::test]
fn alt_arrows_move_the_line(cx: &mut TestAppContext) {
    assert_eq!(buffer_after(cx, "a\nb\nc", 2, &["alt-up"]), "b\na\nc");
    assert_eq!(buffer_after(cx, "a\nb\nc", 2, &["alt-down"]), "a\nc\nb");
}

#[gpui_kit::test]
fn alt_shift_arrows_duplicate_the_line(cx: &mut TestAppContext) {
    // Typing after it shows which copy the caret went to.
    assert_eq!(
        buffer_after(cx, "a\nb", 0, &["alt-shift-up", "x"]),
        "xa\na\nb"
    );
    assert_eq!(
        buffer_after(cx, "a\nb", 0, &["alt-shift-down", "x"]),
        "a\nxa\nb"
    );
}

#[gpui_kit::test]
fn the_delete_key_takes_the_whole_line(cx: &mut TestAppContext) {
    assert_eq!(
        buffer_after(cx, "a\nb\nc", 2, &["secondary-shift-k"]),
        "a\nc"
    );
}

#[gpui_kit::test]
fn the_next_occurrence_joins_the_selection(cx: &mut TestAppContext) {
    let sql = "foo, bar, foo, foo";
    assert_eq!(
        buffer_after(cx, sql, 1, &["secondary-d", "secondary-d", "x"]),
        "x, bar, x, foo"
    );
    assert_eq!(
        buffer_after(cx, sql, 1, &["secondary-shift-l", "x"]),
        "x, bar, x, x"
    );
}

#[gpui_kit::test]
fn cut_and_copy_take_the_line_or_every_selection(cx: &mut TestAppContext) {
    assert_eq!(buffer_after(cx, "a\nb\nc", 2, &["secondary-c"]), "a\nb\nc");
    assert_eq!(clipboard(cx).as_deref(), Some("b\n"));

    assert_eq!(buffer_after(cx, "a\nb\nc", 0, &["secondary-x"]), "b\nc");
    assert_eq!(clipboard(cx).as_deref(), Some("a\n"));

    let twice = ["secondary-d", "secondary-d", "secondary-x"];
    assert_eq!(buffer_after(cx, "foo bar foo", 1, &twice), " bar ");
    assert_eq!(clipboard(cx).as_deref(), Some("foo\nfoo"));
}

#[gpui_kit::test]
fn a_cut_line_comes_back_with_one_undo(cx: &mut TestAppContext) {
    let keys = ["secondary-x", "secondary-z"];
    assert_eq!(buffer_after(cx, "a\nb\nc", 2, &keys), "a\nb\nc");
    let keys = ["secondary-/", "secondary-z"];
    assert_eq!(buffer_after(cx, "a\nb\nc", 2, &keys), "a\nb\nc");
}

#[gpui_kit::test]
fn a_cut_on_a_folded_line_copies_all_it_removes(cx: &mut TestAppContext) {
    let (_database, handle) = session_with_objects(cx);
    let sql = "select (\n  1,\n  2\n)\nfrom t";
    prepare_editor(cx, handle, sql, 0);
    cx.run_until_parked();
    handle
        .update(cx, |session, _, cx| {
            let editor = session.active_editor_for_test(cx).unwrap();
            editor.update(cx, |editor, cx| editor.fold_for_test(0, 3, cx));
        })
        .unwrap();

    press(cx, handle, "secondary-x");
    assert_eq!(buffer(cx, handle), "from t");
    assert_eq!(clipboard(cx).as_deref(), Some("select (\n  1,\n  2\n)\n"));
}
