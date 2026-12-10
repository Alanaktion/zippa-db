//! The settings window and what the settings change.
//!
//! Named for what it covers rather than `settings`, which is the name of the
//! module those settings live in.

use super::*;

#[gpui_kit::test]
fn a_table_opens_with_the_page_size_from_the_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Settings {
            page_size: 25,
            ..Settings::default()
        })
    });

    let (_database, _handle, view) = table_view(cx);

    view.update(cx, |view, cx| {
        assert_eq!(view.limit_for_test(), 25);
        assert_eq!(
            view.query(cx),
            "select * from items limit 25 offset 0",
            "the page size should reach the statement"
        );
    });
}

#[gpui_kit::test]
fn every_theme_file_under_assets_themes_is_registered(cx: &mut TestAppContext) {
    cx.update(|cx| {
        init_ui(cx);
        settings::load_builtin_themes(cx);
    });

    let dark = cx.update(|cx| settings::themes_for(ThemeMode::Dark, cx));
    let light = cx.update(|cx| settings::themes_for(ThemeMode::Light, cx));

    // Zippa's own theme, and a couple of the others dropped into
    // `assets/themes` — proof `build.rs`'s directory scan picked up more
    // than just the one file it used to.
    for name in ["Zippa Dark", "Gruvbox Dark", "Ayu Dark", "Catppuccin Mocha"] {
        assert!(
            dark.iter().any(|theme| theme.as_ref() == name),
            "{name} should have parsed and registered itself: {dark:?}"
        );
    }
    for name in ["Zippa Light", "Gruvbox Light", "Ayu Light"] {
        assert!(
            light.iter().any(|theme| theme.as_ref() == name),
            "{name} should have parsed and registered itself: {light:?}"
        );
    }
}

#[gpui_kit::test]
fn the_picker_still_offers_gpui_kits_own_themes_alongside_zippas(cx: &mut TestAppContext) {
    // `load_themes_from_str` merges into the registry rather than replacing
    // it, so `gpui_kit::init`'s own "Default Light"/"Default Dark" stay
    // choosable — Zippa's theme is only the default when nothing is picked.
    cx.update(|cx| {
        init_ui(cx);
        settings::load_builtin_themes(cx);
    });

    let light = cx.update(|cx| settings::themes_for(ThemeMode::Light, cx));
    let dark = cx.update(|cx| settings::themes_for(ThemeMode::Dark, cx));

    assert!(
        light.iter().any(|name| name.as_ref() == "Default Light"),
        "gpui-kit's own light theme should still be offered: {light:?}"
    );
    assert!(
        dark.iter().any(|name| name.as_ref() == "Default Dark"),
        "gpui-kit's own dark theme should still be offered: {dark:?}"
    );
}

#[gpui_kit::test]
fn the_settings_window_is_opened_once(cx: &mut TestAppContext) {
    cx.update(init_ui);

    // A second press while the window is still opening (GPUI opens one
    // asynchronously) must not open another.
    cx.update(|cx| {
        settings_window::open(cx);
        settings_window::open(cx);
    });
    cx.run_until_parked();
    let opened = cx.update(|cx| cx.windows().len());
    assert_eq!(opened, 1, "the settings window did not open exactly once");

    cx.update(settings_window::open);
    cx.run_until_parked();
    let reopened = cx.update(|cx| cx.windows().len());
    assert_eq!(
        reopened, 1,
        "opening the settings again should raise the window already open"
    );
}

#[gpui_kit::test]
fn the_settings_window_shows_its_pages(cx: &mut TestAppContext) {
    cx.update(init_ui);
    cx.update(settings_window::open);
    cx.run_until_parked();

    let handle = cx
        .update(|cx| cx.windows().first().copied())
        .expect("the settings window did not open");

    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
        let settings = window.find("settings");
        assert!(settings.visible(), "the settings pages are not on screen");
        assert!(
            settings.bounds().size.width > px(0.),
            "the settings pages collapsed: {:?}",
            settings.bounds()
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn scrollbars_stay_on_screen_unless_the_setting_says_otherwise(cx: &mut TestAppContext) {
    cx.update(init_ui);
    let _handle = cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), |window, cx| {
        Workspace::with_state_for_test(WorkspaceState::default(), window, cx)
    });

    let mode = |cx: &mut TestAppContext| cx.update(|cx| Theme::global(cx).scrollbar_mode);

    assert_eq!(
        mode(cx),
        ScrollbarMode::Always,
        "a wide result is scrolled sideways by dragging its scrollbar, so it has to be there"
    );

    cx.update(|cx| settings::update(cx, |settings| settings.always_show_scrollbars = false));
    assert_ne!(
        mode(cx),
        ScrollbarMode::Always,
        "turning the setting off should hand the decision back to the system"
    );

    cx.update(|cx| settings::update(cx, |settings| settings.always_show_scrollbars = true));
    assert_eq!(mode(cx), ScrollbarMode::Always);
}

#[gpui_kit::test]
fn the_reduce_motion_setting_drives_gpui(cx: &mut TestAppContext) {
    cx.update(init_ui);

    // The fixture turns reduced motion on so one-shot animations settle;
    // the setting is what should own the flag, so toggling it off must
    // clear the flag the fixture set, and toggling it back on must set it.
    cx.update(|cx| settings::update(cx, |settings| settings.reduce_motion = true));
    cx.update(|cx| settings::update(cx, |settings| settings.reduce_motion = false));
    assert!(
        !cx.update(|cx| cx.reduce_motion()),
        "turning the setting off should clear reduced motion"
    );

    cx.update(|cx| settings::update(cx, |settings| settings.reduce_motion = true));
    assert!(
        cx.update(|cx| cx.reduce_motion()),
        "turning the setting on should set reduced motion"
    );
}

#[gpui_kit::test]
fn other_settings_leave_reduced_motion_alone(cx: &mut TestAppContext) {
    cx.update(init_ui);
    cx.update(|cx| cx.set_global(Settings::default()));

    // The fixture's reduced motion is not the setting's to undo: changing
    // something else must not write the (off) motion setting over it.
    cx.update(|cx| settings::update(cx, |settings| settings.stripe_rows = false));
    assert!(
        cx.update(|cx| cx.reduce_motion()),
        "an unrelated change should not turn reduced motion off"
    );
}

#[gpui_kit::test]
fn pinning_the_appearance_overrides_the_system(cx: &mut TestAppContext) {
    cx.update(init_ui);
    // The workspace is what subscribes to the window's appearance.
    let _handle = cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), |window, cx| {
        Workspace::with_state_for_test(WorkspaceState::default(), window, cx)
    });

    let mode = |cx: &mut TestAppContext| cx.update(|cx| Theme::global(cx).mode);

    assert_eq!(
        mode(cx),
        ThemeMode::Light,
        "the default setting should follow the system, which reports light here"
    );

    cx.update(|cx| settings::update(cx, |settings| settings.appearance = Appearance::Dark));
    assert_eq!(
        mode(cx),
        ThemeMode::Dark,
        "a pinned appearance should ignore the system"
    );

    cx.update(|cx| settings::update(cx, |settings| settings.appearance = Appearance::Auto));
    assert_eq!(
        mode(cx),
        ThemeMode::Light,
        "back on auto, the system decides"
    );
}

#[gpui_kit::test]
fn the_zoom_keys_scale_the_ui_and_the_grid_and_reset(cx: &mut TestAppContext) {
    let (_database, handle, view) = table_view(cx);
    cx.update(|cx| {
        cx.set_global(Settings::default());
        crate::keymap::bind(cx);
        settings_window::init(cx);
    });
    let base = cx.update(|cx| Theme::global(cx).font_size);
    let grid = view.update(cx, |view, _| view.grid_for_test());
    let grid_size =
        |cx: &mut TestAppContext| grid.update(cx, |grid, cx| grid.text_size_for_test(cx));
    assert_eq!(grid_size(cx), px(12.), "the grid starts at its old text_xs");

    let press = |cx: &mut TestAppContext, keys: &str| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            window.press(keys, cx);
        })
        .unwrap();
    };

    press(cx, "secondary-=");
    press(cx, "secondary-=");
    assert_eq!(cx.update(|cx| Settings::global(cx).zoom), 125);
    assert_eq!(cx.update(|cx| Theme::global(cx).font_size), base * 1.25);
    assert_eq!(grid_size(cx), px(15.), "the grid's text follows the zoom");

    press(cx, "secondary--");
    assert_eq!(cx.update(|cx| Settings::global(cx).zoom), 110);

    press(cx, "secondary-0");
    assert_eq!(cx.update(|cx| Settings::global(cx).zoom), 100);
    assert_eq!(cx.update(|cx| Theme::global(cx).font_size), base);
    assert_eq!(grid_size(cx), px(12.));

    // A size of its own, apart from the zoom, and the editor's stays put.
    cx.update(|cx| settings::update(cx, |settings| settings.grid_font_size = 16));
    assert_eq!(grid_size(cx), px(16.));
    assert_eq!(
        cx.update(|cx| settings::editor_font_size(cx)),
        px(f32::from(settings::DEFAULT_EDITOR_FONT_SIZE))
    );
}
