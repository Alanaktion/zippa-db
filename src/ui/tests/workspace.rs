//! Connections in tabs of their own, and the toolbar over them.

use super::*;

#[gpui_kit::test]
fn each_connection_opens_in_a_tab_of_its_own(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    assert_eq!(
        titles(cx, &handle),
        ["New connection"],
        "the window should start on the connection manager"
    );

    let first = connect(cx, &handle);
    assert_eq!(
        titles(cx, &handle),
        [first.config().display_name()],
        "connecting should turn the tab it was opened from into the session"
    );

    new_connection(cx, &handle);
    assert_eq!(
        titles(cx, &handle),
        [first.config().display_name(), "New connection".to_string()]
    );
    assert_eq!(active(cx, &handle), 1, "a new tab comes to the front");

    let second = connect(cx, &handle);
    assert_eq!(
        titles(cx, &handle),
        [
            first.config().display_name(),
            second.config().display_name()
        ],
        "both connections should stay open"
    );
}

#[gpui_kit::test]
fn a_connection_tab_names_the_connection_and_its_database(cx: &mut TestAppContext) {
    let handle = workspace(cx);

    // An unnamed SQLite connection takes the file's name as its own, so the
    // one line it draws already says which database it is on.
    let database = connect(cx, &handle);
    let unnamed = crate::db::file_name(&database.config().database);
    assert_eq!(
        labels(cx, &handle),
        [unnamed.as_str()],
        "an unnamed connection should not repeat its database under its name"
    );

    // Named, the two are different things and both are worth a line.
    new_connection(cx, &handle);
    let named = connect_named(cx, &handle, "Reporting");
    let named_file = crate::db::file_name(&named.config().database);
    assert_eq!(
        labels(cx, &handle),
        [unnamed, format!("Reporting · {named_file}")],
        "a named connection should name the database it is on"
    );
}

#[gpui_kit::test]
fn the_connection_bar_only_shows_with_more_than_one_tab(cx: &mut TestAppContext) {
    let handle = workspace(cx);

    let bar = |cx: &mut TestAppContext, expect: bool| {
        let found = cx
            .update_window(handle.window.into(), |_, window, cx| {
                window.render_frame(cx);
                window.try_find("connection-bar").is_some()
            })
            .unwrap();
        assert_eq!(found, expect, "the connection bar's visibility");
    };

    // A single connection — the manager included — needs no strip.
    bar(cx, false);

    let _database = connect(cx, &handle);
    bar(cx, false);

    new_connection(cx, &handle);
    bar(cx, true);
}

#[gpui_kit::test]
fn the_shortcut_opens_the_editor_on_the_welcome_screen(cx: &mut TestAppContext) {
    let handle = workspace(cx);

    // Nothing has been clicked yet, so the keystroke has only the launcher's
    // own context to travel through.
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.press("secondary-n", cx);
    })
    .unwrap();

    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");

    assert!(
        welcome.update(cx, |welcome, _| welcome.editor_open_for_test()),
        "the new-connection shortcut should open the editor on the welcome screen"
    );
    assert_eq!(
        titles(cx, &handle),
        ["New connection"],
        "opening the editor should not add another connection tab"
    );
}

#[gpui_kit::test]
fn switching_connections_leaves_each_session_where_it_was(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let _first = connect(cx, &handle);

    let sql_of = |cx: &mut TestAppContext| {
        let session = handle
            .update(cx, |workspace, _, _| workspace.active_session_for_test())
            .unwrap()
            .expect("the active tab should be a session");
        session.update(cx, |session, cx| session.active_sql(cx))
    };
    let type_sql = |cx: &mut TestAppContext, sql: &str| {
        let session = handle
            .update(cx, |workspace, _, _| workspace.active_session_for_test())
            .unwrap()
            .expect("the active tab should be a session");
        handle
            .update(cx, |_, window, cx| {
                session.update(cx, |session, cx| {
                    session.prepare_active_editor_for_test(sql, window, cx)
                })
            })
            .unwrap();
    };

    type_sql(cx, "select 1");

    new_connection(cx, &handle);
    let _second = connect(cx, &handle);
    type_sql(cx, "select 2");

    // Back one tab, and the first session is as it was left.
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.press("secondary-shift-[", cx);
    })
    .unwrap();

    assert_eq!(
        active(cx, &handle),
        0,
        "the shortcut should step back a tab"
    );
    assert_eq!(sql_of(cx), "select 1");

    cx.update_window(handle.window.into(), |_, window, cx| {
        window.press("secondary-shift-]", cx);
    })
    .unwrap();

    assert_eq!(active(cx, &handle), 1);
    assert_eq!(sql_of(cx), "select 2");
}

#[gpui_kit::test]
fn the_move_keys_reorder_the_connection_tabs(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let first = connect(cx, &handle);
    new_connection(cx, &handle);
    let second = connect(cx, &handle);
    new_connection(cx, &handle);
    let third = connect(cx, &handle);
    let names = |connections: [&TempDatabase; 3]| {
        connections.map(|connection| connection.config().display_name())
    };
    assert_eq!(titles(cx, &handle), names([&first, &second, &third]));
    assert_eq!(active(cx, &handle), 2);

    let press = |cx: &mut TestAppContext, keys: &str| {
        cx.update_window(handle.window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            window.press(keys, cx);
        })
        .unwrap();
    };

    press(cx, "ctrl-shift-pageup");
    assert_eq!(
        titles(cx, &handle),
        names([&first, &third, &second]),
        "the active tab should move one place left"
    );
    assert_eq!(active(cx, &handle), 1, "and stay the active one");

    press(cx, "ctrl-shift-pageup");
    press(cx, "ctrl-shift-pageup");
    assert_eq!(
        titles(cx, &handle),
        names([&third, &first, &second]),
        "the first place is as far left as a tab goes"
    );
    assert_eq!(active(cx, &handle), 0);

    press(cx, "ctrl-shift-pagedown");
    assert_eq!(titles(cx, &handle), names([&first, &third, &second]));
    assert_eq!(active(cx, &handle), 1);

    // The saved state follows the bar, so the next launch restores this
    // order with the same tab in front.
    let state = handle
        .update(cx, |workspace, _, cx| workspace.state_for_test(cx))
        .unwrap();
    assert_eq!(state.sessions.len(), 3);
    assert_eq!(state.active, 1);
}

#[gpui_kit::test]
fn a_tab_dragged_onto_another_takes_its_place(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let first = connect(cx, &handle);
    new_connection(cx, &handle);
    let second = connect(cx, &handle);
    new_connection(cx, &handle);
    let third = connect(cx, &handle);

    // The first tab dragged onto the far half of the second: they swap, and
    // the tab in front stays in front. (The test window is too narrow for
    // the third tab's middle to be on screen.)
    let mut window = VisualTestContext::from_window(handle.window.into(), cx);
    window.update(|window, cx| window.draw(cx).clear(cx));
    let from = window
        .debug_bounds("connection-tab-0")
        .expect("the first tab is drawn")
        .center();
    let target = window
        .debug_bounds("connection-tab-1")
        .expect("the second tab is drawn");
    let to = point(target.center().x + px(10.), target.center().y);
    window.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    window.simulate_mouse_move(
        point(from.x + px(10.), from.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    window.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    window.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    window.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    window.run_until_parked();

    assert_eq!(
        titles(cx, &handle),
        [
            second.config().display_name(),
            first.config().display_name(),
            third.config().display_name()
        ]
    );
    assert_eq!(
        active(cx, &handle),
        2,
        "the third connection is still in front"
    );
}

#[gpui_kit::test]
fn closing_a_connection_tab_leaves_the_others(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let _first = connect(cx, &handle);
    new_connection(cx, &handle);
    let second = connect(cx, &handle);

    click(cx, &handle, "close-connection-0");

    assert_eq!(
        titles(cx, &handle),
        [second.config().display_name()],
        "closing one connection should leave the other open"
    );
    assert_eq!(active(cx, &handle), 0);
}

#[gpui_kit::test]
fn closing_the_last_connection_leaves_the_manager(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let _database = connect(cx, &handle);

    // A lone connection has no strip to close it from, so the shortcut (and
    // the menu item behind it) is the way out.
    press_workspace(cx, &handle, "secondary-shift-w");

    assert_eq!(
        titles(cx, &handle),
        ["New connection"],
        "the window always has a tab to open a connection from"
    );
}

#[gpui_kit::test]
fn closing_a_connection_tab_with_unsaved_changes_asks_first(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let first = connect(cx, &handle);

    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the active tab should be a session");
    handle
        .update(cx, |_, window, cx| {
            session.update(cx, |session, cx| {
                session.prepare_active_editor_for_test("select 1", window, cx)
            })
        })
        .unwrap();

    press_workspace(cx, &handle, "secondary-shift-w");
    assert_eq!(
        titles(cx, &handle),
        [first.config().display_name()],
        "a connection with unsaved changes should not close until the question is answered"
    );

    // Saying no leaves the tab open, still connected.
    click(cx, &handle, "cancel");
    assert_eq!(titles(cx, &handle), [first.config().display_name()]);

    // Saying yes closes it despite the unsaved changes.
    press_workspace(cx, &handle, "secondary-shift-w");
    click(cx, &handle, "ok");
    assert_eq!(
        titles(cx, &handle),
        ["New connection"],
        "confirming should close the connection"
    );
}

#[gpui_kit::test]
fn disconnecting_returns_the_tab_to_the_manager(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let first = connect(cx, &handle);
    new_connection(cx, &handle);
    let _second = connect(cx, &handle);

    // Disconnect has no key (⌘D is the editor's Select Next Occurrence), so
    // it is sent the way the menu item sends it, from the sidebar filter.
    click(cx, &handle, "object-filter");
    dispatch_workspace(cx, &handle, Box::new(crate::ui::session::Disconnect));

    assert_eq!(
        titles(cx, &handle),
        [first.config().display_name(), "New connection".to_string()],
        "disconnecting should keep the tab and show the manager in it"
    );
    assert_eq!(
        active(cx, &handle),
        1,
        "the tab that was disconnected stays in front"
    );
}

#[gpui_kit::test]
fn command_d_outside_the_editor_does_not_disconnect(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let first = connect(cx, &handle);

    // The chord the editor uses for Select Next Occurrence, pressed with the
    // focus elsewhere, must not end the session.
    click(cx, &handle, "object-filter");
    press_workspace(cx, &handle, "secondary-d");

    assert_eq!(
        titles(cx, &handle),
        [first.config().display_name()],
        "⌘D should no longer disconnect"
    );
}

#[gpui_kit::test]
fn disconnecting_with_unsaved_changes_asks_first(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let first = connect(cx, &handle);

    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the active tab should be a session");
    handle
        .update(cx, |_, window, cx| {
            session.update(cx, |session, cx| {
                session.prepare_active_editor_for_test("select 1", window, cx)
            })
        })
        .unwrap();

    // Disconnect has no key (⌘D is the editor's Select Next Occurrence), so
    // it is sent the way the menu item sends it, from the sidebar filter.
    click(cx, &handle, "object-filter");
    dispatch_workspace(cx, &handle, Box::new(crate::ui::session::Disconnect));
    assert_eq!(
        titles(cx, &handle),
        [first.config().display_name()],
        "a connection with unsaved changes should not disconnect until the question is answered"
    );

    // Saying no leaves it connected.
    click(cx, &handle, "cancel");
    assert_eq!(titles(cx, &handle), [first.config().display_name()]);
    cx.run_until_parked();

    // The action goes to whatever holds the focus, so put it somewhere
    // deterministic rather than depending on where the closed dialog leaves
    // it.
    click(cx, &handle, "object-filter");

    // Saying yes disconnects it, keeping the tab for the next connection.
    dispatch_workspace(cx, &handle, Box::new(crate::ui::session::Disconnect));
    click(cx, &handle, "ok");
    cx.run_until_parked();
    assert_eq!(
        titles(cx, &handle),
        ["New connection"],
        "confirming should disconnect the connection"
    );
}

#[gpui_kit::test]
fn the_title_bar_offers_no_search_without_a_connection(cx: &mut TestAppContext) {
    let handle = workspace(cx);

    // The launcher has nothing to search, so the field is not drawn rather
    // than drawn dimmed.
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            window.try_find("quick-switcher").is_none(),
            "the search field should wait for a connection"
        );
        assert!(
            window.try_find("connection").is_none(),
            "there is no connection to name yet"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn the_title_bar_names_where_we_are_and_nothing_else(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let _database = connect(cx, &handle);

    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        for id in ["connection", "database", "quick-switcher"] {
            assert!(
                window.find(id).visible(),
                "{id} is missing from the title bar"
            );
        }
        // The commands that used to be icons here live in the menu bar, the
        // breadcrumb menus, and the sidebar's schema menu now.
        for id in ["refresh", "new-query", "new-connection", "settings"] {
            assert!(
                window.try_find(id).is_none(),
                "{id} should have left the title bar for the menus"
            );
        }
    })
    .unwrap();
}

/// macOS keeps the native menu bar, so there is nothing in the window to find.
#[cfg(not(target_os = "macos"))]
#[gpui_kit::test]
fn the_menus_lead_the_title_bar_off_macos(cx: &mut TestAppContext) {
    // The menus have to be in place before the workspace builds its bar,
    // the way `main` sets them up first.
    cx.update(|cx| {
        init_ui(cx);
        crate::menu::init(cx);
    });
    let handle = workspace(cx);
    let _database = connect(cx, &handle);

    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        // Merged into the bar rather than given a row of their own: the
        // menus sit inside it, ahead of the breadcrumbs.
        let bar = window.find("title-bar").bounds();
        let menus = window.find("title-bar-menus").bounds();
        assert!(
            menus.size.width > px(100.) && contains(bar, menus),
            "the menus should sit inside the title bar: {menus:?} in {bar:?}"
        );
        let connection = window.find("connection").bounds();
        assert!(
            connection.left() >= menus.right(),
            "the breadcrumbs should follow the menus: {connection:?} after {menus:?}"
        );
        // The search moves to the trailing edge, where the bar ends.
        let search = window.find("quick-switcher").bounds();
        assert!(
            bar.right() - search.right() < px(120.),
            "the search should sit at the end of the bar: {search:?} in {bar:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn many_connection_tabs_scroll_inside_the_bar(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let _database = connect(cx, &handle);
    for _ in 0..20 {
        new_connection(cx, &handle);
    }

    // The outer bar wraps every screen, so a connection tab strip that grew
    // with its tabs would push the session — and the toolbar above it — out of
    // the window.
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.render_frame(cx);
        let viewport = Bounds {
            origin: Default::default(),
            size: size(px(WINDOW.0), px(WINDOW.1)),
        };
        for id in ["connection-bar", "welcome-new-connection"] {
            let found = window.find(id);
            assert!(
                contains(viewport, found.bounds()),
                "{id} ran outside the window with 21 connection tabs open: {:?}",
                found.bounds()
            );
        }
    })
    .unwrap();
}

#[gpui_kit::test]
fn restored_connections_reopen_their_tabs_in_order(cx: &mut TestAppContext) {
    let database = runtime::block_on(TempDatabase::new());
    let config = database.config();
    let state = WorkspaceState {
        active: 0,
        sessions: vec![SessionState {
            connection: config.id,
            database: Some(config.database.clone()),
            active: 1,
            panels: vec![
                PanelState::Query {
                    title: "Query 1".into(),
                    sql: "select 1".into(),
                    file: None,
                    variables: vec![],
                    saved_as: None,
                    limit_enabled: None,
                    limit_rows: None,
                },
                PanelState::Query {
                    title: "Query 2".into(),
                    sql: "select 2".into(),
                    file: None,
                    variables: vec![],
                    saved_as: None,
                    limit_enabled: None,
                    limit_rows: None,
                },
            ],
        }],
        ..WorkspaceState::default()
    };

    let (_dir, handle) = restored_workspace(cx, state, vec![config.clone()]);
    cx.run_until_parked();

    assert_eq!(
        titles(cx, &handle),
        [config.display_name()],
        "the saved connection should reopen as a session tab"
    );
    assert_eq!(active(cx, &handle), 0);

    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the restored connection should have become a session");
    assert_eq!(
        session.read_with(cx, |session, cx| session.tab_titles(cx)),
        ["Query 1", "Query 2"],
        "the tabs should come back in order, with no leftover empty editor"
    );
    assert_eq!(
        session.read_with(cx, |session, cx| session.active_sql(cx)),
        "select 2",
        "the saved active tab should be the one showing"
    );
}

#[gpui_kit::test]
fn a_restored_file_tab_reads_its_file_to_decide_dirty(cx: &mut TestAppContext) {
    let file_dir = ScratchDir::new();
    let file = file_dir.file("report.sql", "select 1;\n");

    let database = runtime::block_on(TempDatabase::new());
    let config = database.config();
    let state = WorkspaceState {
        sessions: vec![SessionState {
            connection: config.id,
            database: Some(config.database.clone()),
            active: 0,
            panels: vec![PanelState::Query {
                title: "report.sql".into(),
                // The saved buffer differs from what is on disk, so the tab is
                // unsaved work once the file has been read back.
                sql: "select 2;\n".into(),
                file: Some(file),
                variables: vec![],
                saved_as: None,
                limit_enabled: None,
                limit_rows: None,
            }],
        }],
        ..WorkspaceState::default()
    };

    let (_config_dir, handle) = restored_workspace(cx, state, vec![config]);
    cx.run_until_parked();

    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the restored connection should have become a session");
    assert!(
        session.read_with(cx, |session, cx| session.tab_is_dirty_for_test(0, cx)),
        "a restored buffer that differs from its file should show as unsaved"
    );
}

#[gpui_kit::test]
fn a_restored_table_tab_replaces_the_empty_editor(cx: &mut TestAppContext) {
    let database = runtime::block_on(TempDatabase::new());
    let config = database.config();
    let state = WorkspaceState {
        sessions: vec![SessionState {
            connection: config.id,
            database: Some(config.database.clone()),
            active: 0,
            panels: vec![PanelState::Table {
                object: DatabaseObject {
                    schema: None,
                    name: "items".into(),
                    kind: ObjectKind::Table,
                },
                filters: Vec::new(),
            }],
        }],
        ..WorkspaceState::default()
    };

    let (_dir, handle) = restored_workspace(cx, state, vec![config]);
    cx.run_until_parked();

    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the restored connection should have become a session");
    assert_eq!(
        session.read_with(cx, |session, cx| session.tab_titles(cx)),
        ["items"],
        "a restored table should not leave the empty editor beside it"
    );
}

#[gpui_kit::test]
fn a_restore_with_no_tabs_keeps_the_empty_editor(cx: &mut TestAppContext) {
    let database = runtime::block_on(TempDatabase::new());
    let config = database.config();
    let state = WorkspaceState {
        sessions: vec![SessionState {
            connection: config.id,
            database: Some(config.database.clone()),
            active: 0,
            panels: Vec::new(),
        }],
        ..WorkspaceState::default()
    };

    let (_dir, handle) = restored_workspace(cx, state, vec![config]);
    cx.run_until_parked();

    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the restored connection should have become a session");
    assert_eq!(
        session.read_with(cx, |session, cx| session.tab_titles(cx)),
        ["Query 1"],
        "a session always shows one editor"
    );
}

#[gpui_kit::test]
fn a_connection_deleted_since_the_last_run_is_skipped(cx: &mut TestAppContext) {
    let database = runtime::block_on(TempDatabase::new());
    let config = database.config();
    let state = WorkspaceState {
        sessions: vec![
            SessionState {
                connection: config.id,
                database: Some(config.database.clone()),
                active: 0,
                panels: vec![PanelState::Query {
                    title: "Query 1".into(),
                    sql: "select 1".into(),
                    file: None,
                    variables: vec![],
                    saved_as: None,
                    limit_enabled: None,
                    limit_rows: None,
                }],
            },
            SessionState {
                connection: Uuid::new_v4(),
                database: None,
                active: 0,
                panels: vec![PanelState::Query {
                    title: "Query 1".into(),
                    sql: "select 2".into(),
                    file: None,
                    variables: vec![],
                    saved_as: None,
                    limit_enabled: None,
                    limit_rows: None,
                }],
            },
        ],
        ..WorkspaceState::default()
    };

    let (_dir, handle) = restored_workspace(cx, state, vec![config.clone()]);
    cx.run_until_parked();

    assert_eq!(
        titles(cx, &handle),
        [config.display_name()],
        "a connection that no longer exists should not get a tab"
    );
}

#[gpui_kit::test]
fn a_failed_reconnect_keeps_its_tabs_for_retrying(cx: &mut TestAppContext) {
    // A SQLite file that is not there: `open` refuses to create it, so the
    // connection fails the way a server being down would.
    let mut config = ConnectionConfig::new(Engine::Sqlite);
    config.database = std::env::temp_dir()
        .join(format!("zippa-missing-{}.sqlite", Uuid::new_v4()))
        .to_string_lossy()
        .into_owned();
    let state = WorkspaceState {
        sessions: vec![SessionState {
            connection: config.id,
            database: Some(config.database.clone()),
            active: 0,
            panels: vec![PanelState::Query {
                title: "Query 1".into(),
                sql: "select 1".into(),
                file: None,
                variables: vec![],
                saved_as: None,
                limit_enabled: None,
                limit_rows: None,
            }],
        }],
        ..WorkspaceState::default()
    };

    let (_dir, handle) = restored_workspace(cx, state.clone(), vec![config]);
    cx.run_until_parked();

    assert_eq!(
        titles(cx, &handle),
        ["New connection"],
        "a connection that cannot be reopened stays on the launcher"
    );
    assert_eq!(
        handle
            .view
            .read_with(cx, |workspace, cx| workspace.state_for_test(cx)),
        state,
        "the tabs should still be recorded while the connect is outstanding"
    );
}

#[gpui_kit::test]
fn a_restored_state_round_trips_through_snapshot(cx: &mut TestAppContext) {
    let database = runtime::block_on(TempDatabase::new());
    let config = database.config();
    let state = WorkspaceState {
        active: 0,
        sessions: vec![SessionState {
            connection: config.id,
            database: Some(config.database.clone()),
            active: 1,
            panels: vec![
                PanelState::Query {
                    title: "Query 1".into(),
                    sql: "select 1".into(),
                    file: None,
                    variables: vec![],
                    saved_as: None,
                    limit_enabled: None,
                    limit_rows: None,
                },
                PanelState::Table {
                    object: DatabaseObject {
                        schema: None,
                        name: "items".into(),
                        kind: ObjectKind::Table,
                    },
                    filters: vec![FilterSpec {
                        column: "name".into(),
                        operator: Operator::Equals,
                        value: "alpha".into(),
                    }],
                },
            ],
        }],
        ..WorkspaceState::default()
    };

    let (_dir, handle) = restored_workspace(cx, state.clone(), vec![config]);
    cx.run_until_parked();

    let round_tripped = handle
        .view
        .read_with(cx, |workspace, cx| workspace.state_for_test(cx));
    assert_eq!(
        round_tripped, state,
        "a restored window should snapshot back to the state it came from, filters included"
    );
}

#[gpui_kit::test]
fn clicking_a_saved_connection_opens_it(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let (_database, id) = saved_connection(cx, &handle);
    let target = gpui_kit::SharedString::from(format!("connect-{id}"));

    // A card is the connect target now, so a single click opens it.
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.click(target.clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(
        handle
            .update(cx, |workspace, _, _| workspace
                .active_session_for_test()
                .is_some())
            .unwrap(),
        "a click on the card should open the connection"
    );
}

#[gpui_kit::test]
fn a_recorded_crash_opens_its_report(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("zippa-db-crash-ui-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("could not create the scratch directory");
    crate::db::store::set_config_dir_for_test(dir.clone());
    std::fs::write(
        dir.join("crashes.log"),
        "=== Zippa DB crashed at 2026-09-26 ===\nmessage: boom\n",
    )
    .expect("could not write the crash log");

    let handle = workspace_from(cx, WorkspaceState::default());
    cx.run_until_parked();

    assert!(
        workspace_dialog_open(cx, &handle),
        "the recorded crash should open its report as a dialog"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
