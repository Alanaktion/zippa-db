//! Paging, refreshing and sorting a table view, and the edits they would lose.

use super::*;
use crate::ui::table_view::RowCount;

#[gpui_kit::test]
fn the_table_view_pages_through_rows(cx: &mut TestAppContext) {
    let (_database, _handle, view) = table_view(cx);

    view.update(cx, |view, cx| {
        assert_eq!(view.page_for_test(), 0);
        assert_eq!(view.limit_for_test(), 500);
        assert_eq!(view.query(cx), "select * from items limit 500 offset 0");

        // A short first page means there is nothing after it.
        view.set_loaded_rows_for_test(2);
        assert_eq!(view.can_page_for_test(), (false, false));

        // A full page suggests there is.
        view.set_loaded_rows_for_test(500);
        assert_eq!(view.can_page_for_test(), (false, true));

        view.go_for_test(1, cx);
        assert_eq!(view.page_for_test(), 1);
        assert_eq!(view.query(cx), "select * from items limit 500 offset 500");
        assert!(view.can_page_for_test().0, "page 2 can go back");
    });
}

#[gpui_kit::test]
fn paging_asks_before_it_discards_staged_edits(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "never written");

    // A new page is a new set of rows, so the old ones' edits would go with
    // them; the footer asks instead of turning the page.
    view.update(cx, |view, cx| view.go_for_test(1, cx));
    cx.run_until_parked();

    view.update(cx, |view, cx| {
        assert_eq!(view.page_for_test(), 0, "the page should be held back");
        assert_eq!(
            view.grid_for_test().read(cx).staged(cx).len(),
            1,
            "the edit should still be there while the question stands"
        );
    });

    // Saying no leaves everything where it was.
    click_in_session(cx, handle, "keep-edits");
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert_eq!(view.page_for_test(), 0);
        assert_eq!(view.grid_for_test().read(cx).staged(cx).len(), 1);
    });

    // Saying yes throws the edit away and turns the page.
    view.update(cx, |view, cx| view.go_for_test(1, cx));
    cx.run_until_parked();
    click_in_session(cx, handle, "discard-and-continue");
    cx.run_until_parked();

    view.update(cx, |view, cx| {
        assert_eq!(view.page_for_test(), 1, "the page should turn now");
        assert!(view.grid_for_test().read(cx).staged(cx).is_empty());
    });
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string()),
        "paging away from an edit must not write it"
    );
}

#[gpui_kit::test]
fn refresh_asks_before_it_discards_staged_edits(cx: &mut TestAppContext) {
    let (database, handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "never written");

    handle
        .update(cx, |session, _, cx| session.refresh(cx))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        view.read_with(cx, |view, cx| view
            .grid_for_test()
            .read(cx)
            .staged(cx)
            .len()),
        1,
        "refresh should ask rather than reread the rows under the edit"
    );

    click_in_session(cx, handle, "discard-and-continue");
    cx.run_until_parked();

    view.update(cx, |view, cx| {
        assert!(view.grid_for_test().read(cx).staged(cx).is_empty());
        assert_eq!(
            view.grid_for_test().read(cx).cell_for_test(0, 1, cx),
            Some("alpha".to_string()),
            "the page should be back to what the server has"
        );
    });
    assert_eq!(
        runtime::block_on(name_of(&database, 1)),
        Some("alpha".to_string()),
        "a refused edit must not reach the server"
    );
}

#[gpui_kit::test]
fn sorting_asks_and_puts_the_header_back_when_it_is_refused(cx: &mut TestAppContext) {
    let (_database, handle, view) = table_view(cx);
    cx.run_until_parked();

    stage_cell(cx, &view, 0, 1, "never written");

    view.update(cx, |view, cx| {
        view.sort_for_test("name", ColumnSort::Descending, cx)
    });
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |view, _| view.pending_for_test()),
        "sorting should be held back while edits are waiting"
    );

    click_in_session(cx, handle, "keep-edits");
    cx.run_until_parked();

    view.update(cx, |view, cx| {
        assert_eq!(
            view.grid_for_test().read(cx).sorted_for_test(cx),
            None,
            "a refused sort should leave the header on the order the rows are in"
        );
        assert_eq!(view.grid_for_test().read(cx).staged(cx).len(), 1);
    });
}

/// Five races, for paging two at a time.
const FIVE_RACES: &str = "create table races (id integer primary key, name text); \
     insert into races (id, name) values \
     (1, 'city 10k'), (2, 'trail 50k'), (3, 'marathon'), (4, 'half'), (5, 'mile');";

#[gpui_kit::test]
fn the_footer_counts_the_rows_and_says_which_page(cx: &mut TestAppContext) {
    let (_database, _handle, view) = table_view_on(cx, "races", FIVE_RACES);
    cx.run_until_parked();

    view.update(cx, |view, cx| view.set_limit_for_test(2, cx));
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(view.total_for_test(), RowCount::Exact(5));
        assert_eq!(view.position_for_test(), "Rows 1–2 of 5 · page 1 of 3");
    });

    view.update(cx, |view, cx| view.go_for_test(1, cx));
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(view.position_for_test(), "Rows 3–4 of 5 · page 2 of 3");
    });

    // A filter changes which rows match, so the total follows it.
    add_filter(cx, &view, "id", Operator::GreaterOrEqual, "2");
    view.read_with(cx, |view, _| {
        assert_eq!(view.total_for_test(), RowCount::Exact(4));
        assert_eq!(view.position_for_test(), "Rows 1–2 of 4 · page 1 of 2");
    });

    // So does a search.
    view.downgrade()
        .update_in(cx, |view, window, cx| {
            view.set_search_for_test("k", window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(view.total_for_test(), RowCount::Exact(1));
        assert_eq!(view.position_for_test(), "Rows 1–1 of 1 · page 1 of 1");
    });
}

#[gpui_kit::test]
fn paging_keys_turn_the_page_from_the_grid(cx: &mut TestAppContext) {
    let (_database, handle, view) = table_view_on(cx, "races", FIVE_RACES);
    cx.run_until_parked();
    view.update(cx, |view, cx| view.set_limit_for_test(2, cx));
    cx.run_until_parked();

    let page = |cx: &mut TestAppContext| view.read_with(cx, |view, _| view.page_for_test());

    focus_grid(cx, &view);
    press(cx, handle, "secondary-]");
    cx.run_until_parked();
    assert_eq!(page(cx), 1, "next page");

    focus_grid(cx, &view);
    press(cx, handle, "secondary-alt-]");
    cx.run_until_parked();
    assert_eq!(page(cx), 2, "the last page, once the rows are counted");

    focus_grid(cx, &view);
    press(cx, handle, "secondary-]");
    cx.run_until_parked();
    assert_eq!(page(cx), 2, "nothing past the last page");

    focus_grid(cx, &view);
    press(cx, handle, "secondary-[");
    cx.run_until_parked();
    assert_eq!(page(cx), 1, "previous page");

    focus_grid(cx, &view);
    press(cx, handle, "secondary-alt-[");
    cx.run_until_parked();
    assert_eq!(page(cx), 0, "the first page");
}

#[gpui_kit::test]
fn page_up_steps_the_limit_box_without_compounding(cx: &mut TestAppContext) {
    let (_database, handle, view) = table_view(cx);
    cx.run_until_parked();

    handle
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.focus_limit_input_for_test(window, cx));
        })
        .unwrap();

    // A count just under a magnitude threshold, where ten separate
    // magnitude steps would compound: 950 stepped ten times crosses into
    // hundreds and lands on 1500.
    press(cx, handle, "secondary-a");
    for digit in ["9", "5", "0"] {
        press(cx, handle, digit);
    }
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert_eq!(view.limit_input_value_for_test(cx), "950");
        assert_eq!(view.limit_for_test(), 500, "typing alone applies nothing");
    });

    // One step is one magnitude step, in the box only: Enter applies it,
    // the way typing does.
    press(cx, handle, "up");
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert_eq!(view.limit_input_value_for_test(cx), "960");
        assert_eq!(view.limit_for_test(), 500, "stepping alone applies nothing");
    });

    press(cx, handle, "down");
    cx.run_until_parked();
    press(cx, handle, "pageup");
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert_eq!(
            view.limit_input_value_for_test(cx),
            "1050",
            "ten steps at the starting magnitude, applied once"
        );
        assert_eq!(view.limit_for_test(), 500);
    });

    press(cx, handle, "enter");
    cx.run_until_parked();
    view.update(cx, |view, _cx| {
        assert_eq!(view.limit_for_test(), 1050, "Enter applies the stepped box");
    });

    // Page Down from above a thousand is the same burst downward: ten
    // steps at the hundreds magnitude the box started from.
    press(cx, handle, "pagedown");
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert_eq!(
            view.limit_input_value_for_test(cx),
            "50",
            "ten steps down at the starting magnitude, applied once"
        );
        assert_eq!(
            view.limit_for_test(),
            1050,
            "stepping alone applies nothing"
        );
    });
}

#[gpui_kit::test]
fn stepping_the_limit_box_reads_a_fraction_and_clamps(cx: &mut TestAppContext) {
    let (_database, handle, view) = table_view(cx);
    cx.run_until_parked();

    handle
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.focus_limit_input_for_test(window, cx));
        })
        .unwrap();

    // The number mask admits a fraction, so the box can show one; stepping
    // moves from the count shown, not from zero.
    press(cx, handle, "secondary-a");
    for key in ["9", "5", "0", ".", "0"] {
        press(cx, handle, key);
    }
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert_eq!(view.limit_input_value_for_test(cx), "950.0");
    });

    press(cx, handle, "up");
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert_eq!(
            view.limit_input_value_for_test(cx),
            "960",
            "one magnitude step from the fraction shown"
        );
        assert_eq!(view.limit_for_test(), 500, "stepping alone applies nothing");
    });

    // Stepping clamps where Enter clamps, so the box never shows a count
    // Enter would refuse to apply as shown.
    press(cx, handle, "secondary-a");
    for digit in ["9", "9", "9", "5", "0"] {
        press(cx, handle, digit);
    }
    cx.run_until_parked();
    press(cx, handle, "up");
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        assert_eq!(
            view.limit_input_value_for_test(cx),
            "100000",
            "stepped past the maximum, clamped to it"
        );
    });
}
