//! The connection manager: empty state, cards, and the editor's round trips.

use super::*;

use gpui_kit::component::{Theme, ThemeRegistry};

#[gpui_kit::test]
fn the_empty_state_offers_new_connection_and_open_file(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(vec![], cx)
    });

    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        assert!(window.find("empty-new-connection").visible());
        assert!(window.find("open-sqlite-file").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn saving_a_connection_persists_its_colour(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");

    let config = ConnectionConfig {
        name: "Prod DB".into(),
        color: Some(TagColor::Red),
        ..ConnectionConfig::new(Engine::Postgres)
    };
    let id = config.id;

    handle
        .update(cx, |_, window, cx| {
            welcome.update(cx, |welcome, cx| {
                welcome.save_for_test(config.clone(), None, window, cx)
            })
        })
        .unwrap();

    // The write goes to the background executor; let it land before reading it
    // back from the scratch dir.
    cx.run_until_parked();

    // The launcher holds it, and the store wrote it to the scratch dir.
    let color = welcome.update(cx, |welcome, cx| {
        let saved = welcome
            .connections_for_test(cx)
            .iter()
            .find(|c| c.id == id)
            .cloned()
            .expect("the connection should be in the launcher");
        saved.color
    });
    assert_eq!(color, Some(TagColor::Red));

    let loaded = crate::db::store::load().expect("the connection should be on disk");
    assert!(
        loaded
            .iter()
            .any(|c| c.id == id && c.color == Some(TagColor::Red))
    );
}

/// The footgun the production-safety nudge exists to catch: a card for a
/// production-marked, auto-applying connection asks before connecting rather
/// than opening straight away, the way an ordinary card does.
#[gpui_kit::test]
fn connecting_to_a_production_auto_apply_connection_asks_first(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let database = runtime::block_on(TempDatabase::new());
    let config = ConnectionConfig {
        color: Some(TagColor::Red),
        safety: SafetyMode::AutoApply,
        ..database.config()
    };
    let id = config.id;

    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(vec![config], cx)
    });

    click_workspace(
        cx,
        &handle,
        gpui_kit::SharedString::from(format!("connect-{id}")),
    );

    assert!(
        workspace_dialog_open(cx, &handle),
        "a production connection set to auto-apply should ask before connecting"
    );
    assert!(
        handle
            .update(cx, |workspace, _, _| workspace.active_session_for_test())
            .unwrap()
            .is_none(),
        "connecting should wait for confirmation"
    );

    click_workspace(cx, &handle, "ok");

    assert!(
        handle
            .update(cx, |workspace, _, _| workspace.active_session_for_test())
            .unwrap()
            .is_some(),
        "confirming should connect"
    );
}

#[gpui_kit::test]
fn duplicating_a_connection_uses_a_new_id(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");

    let config = ConnectionConfig {
        name: "Original".into(),
        ..ConnectionConfig::new(Engine::Postgres)
    };
    let id = config.id;
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(vec![config], cx)
    });

    handle
        .update(cx, |_, window, cx| {
            welcome.update(cx, |welcome, cx| welcome.duplicate_for_test(id, window, cx))
        })
        .unwrap();

    let ids = welcome.update(cx, |welcome, cx| {
        welcome
            .connections_for_test(cx)
            .iter()
            .map(|c| c.id)
            .collect::<Vec<_>>()
    });
    assert_eq!(ids.len(), 2, "duplicating should add a second connection");
    assert!(ids.contains(&id), "the original should stay");
    assert_eq!(
        ids.iter().filter(|other| **other == id).count(),
        1,
        "the duplicate should have its own id"
    );
}

#[gpui_kit::test]
fn deleting_a_connection_removes_it_and_persists(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");

    let config = ConnectionConfig {
        name: "Doomed".into(),
        ..ConnectionConfig::new(Engine::Postgres)
    };
    let id = config.id;
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(vec![config], cx)
    });

    // The card's `…` menu asks first via `open_alert_dialog` (covered by the
    // workspace close-confirmation test); this is what its Delete button runs.
    handle
        .update(cx, |_, window, cx| {
            welcome.update(cx, |welcome, cx| {
                welcome.delete_confirmed_for_test(id, window, cx)
            })
        })
        .unwrap();

    assert_eq!(
        welcome.update(cx, |welcome, cx| welcome.connections_for_test(cx).len()),
        0,
        "deleting should remove the connection"
    );
    cx.run_until_parked();
    assert!(
        crate::db::store::load()
            .expect("the store should be readable")
            .iter()
            .all(|c| c.id != id),
        "the deleted connection should not be on disk"
    );
}

#[gpui_kit::test]
fn editing_a_connection_leaves_its_stored_password_alone(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");

    let config = ConnectionConfig {
        name: "Prod DB".into(),
        ..ConnectionConfig::new(Engine::Postgres)
    };
    let id = config.id;
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(vec![config], cx)
    });

    // Open the editor on the saved connection, the way its card's `…` menu
    // does. `update_window` rather than `handle.update`: opening a dialog
    // updates the window's `Root`, which the latter already holds.
    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| welcome.edit_for_test(id, window, cx));
    })
    .unwrap();
    assert!(
        welcome.update(cx, |welcome, _| welcome.editor_open_for_test()),
        "the editor should be open on the saved connection"
    );

    // The stored password is never loaded into the form, so an edit that was
    // not about the password has to say "leave it alone" rather than "write an
    // empty one", which would delete it.
    assert_eq!(
        welcome.update(cx, |welcome, cx| welcome
            .editor_password_intent_for_test(cx)),
        None,
        "an untouched password box must not claim a password to write"
    );

    // Typing one still reports it, so the box keeps working.
    draw_workspace(cx, &handle);
    welcome
        .downgrade()
        .update_in(cx, |welcome, window, cx| {
            welcome.focus_editor_password_for_test(window, cx)
        })
        .unwrap();
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.input("hunter2", cx);
    })
    .unwrap();

    assert_eq!(
        welcome.update(cx, |welcome, cx| welcome
            .editor_password_intent_for_test(cx)),
        Some("hunter2".to_string()),
        "typing in the box reports the new password"
    );
}

#[gpui_kit::test]
fn editing_a_connection_keeps_its_last_connected_stamp(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");

    let when = "2026-01-02T03:04:05Z"
        .parse::<jiff::Timestamp>()
        .expect("a timestamp");
    let config = ConnectionConfig {
        name: "Prod DB".into(),
        last_connected: Some(when),
        ..ConnectionConfig::new(Engine::Postgres)
    };
    let id = config.id;
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(vec![config], cx)
    });

    // The editor builds its config fresh from the form, so it carries no stamp;
    // saving must not let that wipe the stored one and drop the card out of
    // most-recent-first order.
    let mut edited = ConnectionConfig::new(Engine::Postgres);
    edited.id = id;
    edited.name = "Prod DB (edited)".into();
    assert!(edited.last_connected.is_none());
    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.save_for_test(edited, None, window, cx)
        });
    })
    .unwrap();

    let saved = welcome.read_with(cx, |welcome, cx| welcome.connections_for_test(cx).to_vec());
    let saved = saved
        .iter()
        .find(|saved| saved.id == id)
        .expect("the edited connection should be saved");
    assert_eq!(saved.name, "Prod DB (edited)");
    assert_eq!(
        saved.last_connected,
        Some(when),
        "editing a connection is not connecting to it, so the stamp survives"
    );
}

#[gpui_kit::test]
fn tag_colors_contrast_in_every_bundled_theme(cx: &mut TestAppContext) {
    cx.update(|cx| {
        init_ui(cx);
        crate::settings::load_builtin_themes(cx);
    });

    cx.update(|cx| {
        let themes = ThemeRegistry::global(cx)
            .themes()
            .values()
            .cloned()
            .collect::<Vec<_>>();

        for config in themes {
            let mode = config.mode;
            {
                let theme = Theme::global_mut(cx);
                theme.mode = mode;
                theme.apply_config(&config);
            }
            let theme = Theme::global(cx);

            for color in TagColor::ALL {
                let background = color.hsla_on(theme);
                let foreground = color.on_color_for(theme);
                let ratio = crate::ui::contrast(background, foreground);
                assert!(
                    ratio >= 4.5,
                    "{} {} text ({:.2}:1) falls below 4.5:1",
                    theme.theme_name(),
                    color.label(),
                    ratio
                );
            }
        }
    });
}

#[gpui_kit::test]
fn engine_marks_read_in_every_bundled_theme(cx: &mut TestAppContext) {
    cx.update(|cx| {
        init_ui(cx);
        crate::settings::load_builtin_themes(cx);
    });

    cx.update(|cx| {
        let themes = ThemeRegistry::global(cx)
            .themes()
            .values()
            .cloned()
            .collect::<Vec<_>>();

        for config in themes {
            let mode = config.mode;
            {
                let theme = Theme::global_mut(cx);
                theme.mode = mode;
                theme.apply_config(&config);
            }
            let theme = Theme::global(cx);

            // The official colours are picked for light surfaces; a dark theme
            // is allowed to move one in lightness, but never below the floor
            // for a mark that is only a shape.
            for engine in Engine::ALL {
                let mark = crate::ui::engine_color(engine, cx);
                let ratio = crate::ui::contrast(mark, theme.background);
                assert!(
                    ratio >= 3.0,
                    "{}'s mark on {} reads at {:.2}:1, below 3:1",
                    engine.label(),
                    theme.theme_name(),
                    ratio
                );
            }
        }
    });
}

#[gpui_kit::test]
fn the_editor_suggests_values_for_the_chosen_engine(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);
    let placeholders = |cx: &mut TestAppContext| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| editor.placeholders_for_test(cx))
        })
    };

    assert_eq!(
        placeholders(cx),
        ["Local PostgreSQL", "postgres", "postgres"].map(String::from)
    );

    fill_editor(cx, &handle, &welcome, Engine::MySql, "");
    assert_eq!(
        placeholders(cx),
        ["Local MySQL", "root", "Optional"].map(String::from),
        "switching engine should swap the suggestions for MySQL's"
    );

    fill_editor(cx, &handle, &welcome, Engine::Sqlite, "");
    let [name, _, database] = placeholders(cx);
    assert_eq!(name, "Local SQLite");
    assert!(
        database.ends_with("database.db"),
        "SQLite's database is a file, so it should suggest a path, not {database:?}"
    );
}

#[gpui_kit::test]
fn testing_a_connection_reports_in_the_dialog(cx: &mut TestAppContext) {
    let config_dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(config_dir.path.clone());

    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);

    // Nothing to connect to yet: the inputs are refused before any attempt.
    fill_editor(cx, &handle, &welcome, Engine::Sqlite, "");
    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.test_connection_for_test(cx))
    });
    cx.run_until_parked();
    assert_eq!(
        editor_status(cx, &welcome),
        "Error: Enter the path to the database file."
    );

    // A file that is not there is the driver's error, shown in the dialog.
    let dir = ScratchDir::new();
    let missing = dir.path.join("missing.db");
    fill_editor(
        cx,
        &handle,
        &welcome,
        Engine::Sqlite,
        &missing.to_string_lossy(),
    );
    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| editor.focus_name_for_test(window, cx))
        });
        window.input("Scratch", cx);
    })
    .unwrap();
    assert_eq!(
        editor_status(cx, &welcome),
        "",
        "typing should clear the result that was about the old inputs"
    );
    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.test_connection_for_test(cx))
    });
    cx.run_until_parked();
    let status = editor_status(cx, &welcome);
    assert!(
        status.starts_with("Error: could not open"),
        "a failed test should say why, not {status:?}"
    );
    assert!(
        !missing.exists(),
        "testing must not create the database file"
    );

    // A real one succeeds, and either way the dialog stays open.
    let database = runtime::block_on(TempDatabase::new());
    fill_editor(
        cx,
        &handle,
        &welcome,
        Engine::Sqlite,
        &database.config().database,
    );
    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.test_connection_for_test(cx))
    });
    cx.run_until_parked();
    assert_eq!(editor_status(cx, &welcome), "succeeded");
    assert!(welcome.update(cx, |welcome, _| welcome.editor_open_for_test()));
    assert!(
        welcome.update(cx, |welcome, cx| welcome
            .connections_for_test(cx)
            .is_empty()),
        "testing a connection should not save it"
    );
}

#[gpui_kit::test]
fn a_port_that_is_not_a_number_is_refused(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);

    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| {
                editor.set_port_for_test("54x2", window, cx)
            })
        });
    })
    .unwrap();
    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.connect_for_test(true, cx))
    });
    cx.run_until_parked();

    assert_eq!(
        editor_status(cx, &welcome),
        "Error: The port must be a number from 1 to 65535."
    );
    assert!(
        welcome.update(cx, |welcome, _| welcome.editor_open_for_test()),
        "a refused connect should leave the dialog open to fix the port"
    );
}

#[gpui_kit::test]
fn connect_saves_a_new_connection(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);
    let database = runtime::block_on(TempDatabase::new());
    let path = database.config().database;
    fill_editor(cx, &handle, &welcome, Engine::Sqlite, &path);

    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.connect_for_test(true, cx))
    });
    cx.run_until_parked();

    assert!(
        crate::db::store::load()
            .expect("the store should be readable")
            .iter()
            .any(|config| config.database == path),
        "Connect should have saved the new connection"
    );
    assert!(
        handle
            .update(cx, |workspace, _, _| workspace.active_session_for_test())
            .unwrap()
            .is_some(),
        "and then connected to it"
    );
}

#[gpui_kit::test]
fn connect_without_saving_leaves_the_list_alone(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);
    let database = runtime::block_on(TempDatabase::new());
    fill_editor(
        cx,
        &handle,
        &welcome,
        Engine::Sqlite,
        &database.config().database,
    );

    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.connect_for_test(false, cx))
    });
    cx.run_until_parked();

    assert!(
        handle
            .update(cx, |workspace, _, _| workspace.active_session_for_test())
            .unwrap()
            .is_some(),
        "the connection should open"
    );
    assert!(
        crate::db::store::load()
            .expect("the store should be readable")
            .is_empty(),
        "without being saved"
    );
}

#[gpui_kit::test]
fn enter_in_a_field_connects(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);
    let database = runtime::block_on(TempDatabase::new());
    fill_editor(
        cx,
        &handle,
        &welcome,
        Engine::Sqlite,
        &database.config().database,
    );
    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| editor.focus_name_for_test(window, cx))
        });
    })
    .unwrap();

    press_workspace(cx, &handle, "enter");

    assert!(
        handle
            .update(cx, |workspace, _, _| workspace.active_session_for_test())
            .unwrap()
            .is_some(),
        "Enter in the name box should connect"
    );
}

#[gpui_kit::test]
fn the_editor_leaves_room_for_the_focus_ring(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    new_connection_editor(cx, &handle);

    // The ring is drawn 3px outside an input's border, and the form's scroll
    // area clips whatever passes its edge.
    const RING: f32 = 3.;
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        let area = window.find("editor-form").bounds();
        for field in ["field-Name", "field-Host", "field-Port", "field-Database"] {
            let input = window.find(field).bounds();
            assert!(
                input.left() - px(RING) >= area.left()
                    && input.right() + px(RING) <= area.right()
                    && input.top() - px(RING) >= area.top(),
                "{field}'s focus ring would be clipped: {input:?} in {area:?}"
            );
        }
    })
    .unwrap();
}

#[gpui_kit::test]
fn the_editor_round_trips_ssl_settings(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");

    let saved = ConnectionConfig {
        ssl: SslConfig {
            mode: SslMode::VerifyFull,
            ca_cert: "/etc/ssl/ca.pem".into(),
            client_cert: "/etc/ssl/client.pem".into(),
            client_key: "/etc/ssl/client.key".into(),
        },
        ..ConnectionConfig::new(Engine::Postgres)
    };
    let id = saved.id;
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(vec![saved.clone()], cx)
    });
    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| welcome.edit_for_test(id, window, cx));
    })
    .unwrap();

    let read = welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.config_for_test(cx))
    });
    assert_eq!(read.ssl, saved.ssl, "the editor should load what was saved");

    // Stepping down to Prefer hides the files but keeps them, so stepping
    // back up does not mean typing them again.
    let read = welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| {
            editor.set_ssl_mode_for_test(SslMode::Prefer, cx);
            editor.config_for_test(cx)
        })
    });
    assert_eq!(read.ssl.mode, SslMode::Prefer);
    assert_eq!(read.ssl.ca_cert, "/etc/ssl/ca.pem");
}

#[gpui_kit::test]
fn a_client_certificate_without_its_key_is_refused(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);

    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| {
                editor.set_ssl_mode_for_test(SslMode::Require, cx);
                editor.set_ssl_files_for_test(["", "client.pem", ""], window, cx)
            })
        });
    })
    .unwrap();
    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.connect_for_test(true, cx))
    });
    cx.run_until_parked();

    assert_eq!(
        editor_status(cx, &welcome),
        "Error: A client certificate needs its private key too."
    );
    assert!(
        welcome.update(cx, |welcome, _| welcome.editor_open_for_test()),
        "a refused connect should leave the dialog open"
    );
}

#[gpui_kit::test]
fn the_editor_round_trips_an_ssh_tunnel(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);

    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| {
                editor.fill_ssh_for_test(
                    SshAuth::Password,
                    ["bastion.internal", "2200", "deploy"],
                    window,
                    cx,
                )
            })
        });
    })
    .unwrap();

    let config = welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.config_for_test(cx))
    });
    assert_eq!(
        config.ssh,
        SshConfig {
            enabled: true,
            host: "bastion.internal".into(),
            port: 2200,
            username: "deploy".into(),
            auth: SshAuth::Password,
            key_path: String::new(),
        }
    );
    // The SSH password box was never typed in, so it claims nothing to write.
    let secrets = welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.secrets_for_test(cx))
    });
    assert_eq!(secrets.ssh, None);
}

/// SQLite takes the same SSH settings, meaning the file is on that host; a
/// half-filled one is refused before anything is downloaded.
#[gpui_kit::test]
fn a_sqlite_file_can_live_on_an_ssh_host(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);

    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| {
                editor.fill_for_test(Engine::Sqlite, "/srv/app/data.sqlite", window, cx);
                editor.fill_ssh_for_test(SshAuth::Agent, ["files.internal", "22", ""], window, cx)
            })
        });
    })
    .unwrap();
    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.connect_for_test(true, cx))
    });
    cx.run_until_parked();
    assert_eq!(editor_status(cx, &welcome), "Error: Enter the SSH user.");

    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| {
                editor.fill_ssh_for_test(
                    SshAuth::Agent,
                    ["files.internal", "22", "deploy"],
                    window,
                    cx,
                )
            })
        });
    })
    .unwrap();
    let config = welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.config_for_test(cx))
    });
    assert_eq!(config.engine, Engine::Sqlite);
    assert!(config.ssh.enabled);
    assert_eq!(config.database, "/srv/app/data.sqlite");
    assert_eq!(
        config.display_target(),
        "files.internal:/srv/app/data.sqlite"
    );
}

#[gpui_kit::test]
fn a_key_file_tunnel_without_a_key_is_refused(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);

    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| {
                editor.fill_ssh_for_test(
                    SshAuth::PrivateKey,
                    ["bastion.internal", "22", "deploy"],
                    window,
                    cx,
                )
            })
        });
    })
    .unwrap();
    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.connect_for_test(true, cx))
    });
    cx.run_until_parked();

    assert_eq!(
        editor_status(cx, &welcome),
        "Error: Enter the path to the SSH private key."
    );
}

/// Two launchers share one list: a connection saved from one tab is not
/// written away again when another tab, opened before it, saves next.
#[gpui_kit::test]
fn launchers_in_two_tabs_keep_each_others_connections(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let (first, second) = handle
        .update(cx, |_, window, cx| {
            (
                cx.new(|cx| Welcome::new(window, cx)),
                cx.new(|cx| Welcome::new(window, cx)),
            )
        })
        .unwrap();

    let staging = ConnectionConfig {
        name: "Staging".into(),
        ..ConnectionConfig::new(Engine::Postgres)
    };
    let local = ConnectionConfig {
        name: "Local".into(),
        ..ConnectionConfig::new(Engine::Postgres)
    };
    handle
        .update(cx, |_, window, cx| {
            second.update(cx, |welcome, cx| {
                welcome.save_for_test(staging.clone(), None, window, cx)
            });
            first.update(cx, |welcome, cx| {
                welcome.save_for_test(local.clone(), None, window, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();

    let shown = first.update(cx, |welcome, cx| {
        welcome
            .connections_for_test(cx)
            .iter()
            .map(|config| config.id)
            .collect::<Vec<_>>()
    });
    assert_eq!(shown, [staging.id, local.id]);
    let saved: Vec<_> = crate::db::store::load()
        .expect("the list should be on disk")
        .into_iter()
        .map(|config| config.id)
        .collect();
    assert_eq!(saved, [staging.id, local.id]);
}

/// A file that is not a list at all is moved aside whole before anything
/// can save over it, and the error says where it went.
#[gpui_kit::test]
fn an_unreadable_connections_file_is_kept_aside(_cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());
    std::fs::create_dir_all(&dir.path).unwrap();
    std::fs::write(dir.path.join("connections.json"), "{ not json").unwrap();

    let error = crate::db::store::load().expect_err("garbage should not parse");
    assert!(
        format!("{error:#}").contains("connections.json.unreadable"),
        "{error:#}"
    );
    assert!(dir.path.join("connections.json.unreadable").exists());
    assert!(!dir.path.join("connections.json").exists());
}

/// One entry this build cannot read costs that entry alone: the rest load,
/// the bad one is kept aside, and an unknown colour costs nothing at all.
#[gpui_kit::test]
fn one_unreadable_connection_is_set_aside_alone(_cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());
    std::fs::create_dir_all(&dir.path).unwrap();
    let good = ConnectionConfig {
        name: "Race Entry".into(),
        ..ConnectionConfig::new(Engine::Sqlite)
    };
    let mut newer_colour = serde_json::to_value(ConnectionConfig {
        name: "Rodeo Ticket".into(),
        ..ConnectionConfig::new(Engine::Postgres)
    })
    .unwrap();
    newer_colour["color"] = "ultraviolet".into();
    let file = serde_json::json!([
        serde_json::to_value(&good).unwrap(),
        {"engine": "Oracle", "name": "From the future"},
        newer_colour,
    ]);
    std::fs::write(dir.path.join("connections.json"), file.to_string()).unwrap();

    let (list, notice) = crate::db::store::load_with_notice().expect("the list should load");
    let names: Vec<_> = list.iter().map(|config| config.name.as_str()).collect();
    assert_eq!(names, ["Race Entry", "Rodeo Ticket"]);
    assert_eq!(list[1].color, None, "an unknown colour reads as none");
    let notice = notice.expect("the set-aside entry should be reported");
    assert!(
        notice.starts_with("1 saved connection could not be read"),
        "{notice}"
    );
    assert!(notice.contains("connections.json.unreadable"), "{notice}");

    let aside = std::fs::read_to_string(dir.path.join("connections.json.unreadable")).unwrap();
    assert!(aside.contains("From the future"), "{aside}");
    // The file no longer holds it, so the next launch reads clean.
    let (_, again) = crate::db::store::load_with_notice().unwrap();
    assert_eq!(again, None);
}

#[gpui_kit::test]
fn a_failed_connect_keeps_the_editor_and_what_was_typed(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());

    let handle = workspace(cx);
    let welcome = new_connection_editor(cx, &handle);
    let missing = dir.path.join("missing").join("nowhere.db");
    let path = missing.to_string_lossy().to_string();
    fill_editor(cx, &handle, &welcome, Engine::Sqlite, &path);

    // Without saving: nothing else holds these settings, so the form must.
    welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.connect_for_test(false, cx))
    });
    cx.run_until_parked();
    assert!(
        welcome.update(cx, |welcome, _| welcome.editor_open_for_test()),
        "a failed connect should leave the editor open"
    );
    let status = editor_status(cx, &welcome);
    assert!(
        status.starts_with("Error: "),
        "the failure should show in the editor, not {status:?}"
    );
    let typed = welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.config_for_test(cx))
    });
    assert_eq!(typed.database, path, "the form should keep what was typed");

    // Saving and failing twice keeps one saved connection, not two: the
    // first save makes the form that connection's editor.
    for _ in 0..2 {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| editor.connect_for_test(true, cx))
        });
        cx.run_until_parked();
    }
    assert_eq!(
        welcome.update(cx, |welcome, cx| welcome.connections_for_test(cx).len()),
        1
    );
    assert!(welcome.update(cx, |welcome, _| welcome.editor_open_for_test()));
    // The save landed, so closing now loses nothing.
    assert!(!welcome.update(cx, |welcome, cx| {
        welcome.with_editor_for_test(cx, |editor, cx| editor.is_dirty_for_test(cx))
    }));
}

#[gpui_kit::test]
fn a_card_connect_failing_under_a_new_editor_shows_on_the_launcher(cx: &mut TestAppContext) {
    let dir = ScratchDir::new();
    crate::db::store::set_config_dir_for_test(dir.path.clone());
    let database = runtime::block_on(TempDatabase::new());
    let config = ConnectionConfig {
        database: dir
            .path
            .join("missing")
            .join("nowhere.db")
            .to_string_lossy()
            .to_string(),
        ..database.config()
    };
    let id = config.id;

    let handle = workspace(cx);
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(vec![config], cx)
    });
    // The card's connect is still out when New connection opens a form.
    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| welcome.open(id, window, cx))
    })
    .unwrap();
    let welcome = new_connection_editor(cx, &handle);
    cx.run_until_parked();

    let error = welcome.update(cx, |welcome, _| welcome.error_for_test());
    assert!(
        error.is_some(),
        "the card's failure belongs on the launcher"
    );
    assert_eq!(
        editor_status(cx, &welcome),
        "",
        "the new form had no part in it"
    );
    assert!(welcome.update(cx, |welcome, _| welcome.editor_open_for_test()));
}

#[gpui_kit::test]
fn escape_closes_an_untouched_editor_and_asks_about_an_edited_one(cx: &mut TestAppContext) {
    let handle = workspace(cx);

    // Nothing typed: Escape just closes.
    let welcome = new_connection_editor(cx, &handle);
    press_workspace(cx, &handle, "escape");
    assert!(!welcome.update(cx, |welcome, _| welcome.editor_open_for_test()));

    // Something typed: Escape asks, a second Escape keeps editing…
    let welcome = new_connection_editor(cx, &handle);
    fill_editor(cx, &handle, &welcome, Engine::Sqlite, "/tmp/typed.db");
    cx.update_window(handle.window.into(), |_, window, cx| {
        welcome.update(cx, |welcome, cx| {
            welcome.with_editor_for_test(cx, |editor, cx| editor.focus_name_for_test(window, cx))
        });
    })
    .unwrap();
    press_workspace(cx, &handle, "escape");
    assert!(welcome.update(cx, |welcome, _| welcome.editor_open_for_test()));
    assert_eq!(editor_status(cx, &welcome), "confirm close");
    press_workspace(cx, &handle, "escape");
    assert!(welcome.update(cx, |welcome, _| welcome.editor_open_for_test()));
    assert_eq!(editor_status(cx, &welcome), "");

    // …and only Discard Changes throws the form away.
    press_workspace(cx, &handle, "escape");
    click_workspace(cx, &handle, "editor-discard");
    assert!(!welcome.update(cx, |welcome, _| welcome.editor_open_for_test()));
}

#[gpui_kit::test]
fn open_sqlite_file_stays_in_the_launcher_once_a_connection_is_saved(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("the active tab should be showing the connection manager");
    welcome.update(cx, |welcome, cx| {
        welcome.set_connections_for_test(vec![ConnectionConfig::new(Engine::Postgres)], cx)
    });

    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        assert!(window.find("welcome-open-sqlite-file").visible());
        assert!(window.find("welcome-new-connection").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_sqlite_path_opens_the_editor_named_after_the_file(cx: &mut TestAppContext) {
    let (_database, handle, _session) = workspace_session(cx);
    let tabs = titles(cx, &handle).len();

    // From a session, as the command line or the menu would: a launcher is
    // opened beside it rather than replacing it.
    // Through `update_window`: the editor is a dialog, which needs the root
    // that `WorkspaceWindow::update` would be holding.
    let workspace = handle.view.clone();
    cx.update_window(handle.window.into(), |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_sqlite_path(PathBuf::from("/data/orders.sqlite3"), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(titles(cx, &handle).len(), tabs + 1);
    let welcome = handle
        .update(cx, |workspace, _, _| workspace.active_welcome_for_test())
        .unwrap()
        .expect("a launcher should be in front");
    let config = welcome
        .read_with(cx, |welcome, cx| welcome.editor_config_for_test(cx))
        .expect("the editor should be open");
    assert_eq!(config.engine, Engine::Sqlite);
    assert_eq!(config.database, "/data/orders.sqlite3");
    assert_eq!(config.name, "orders");
}

#[test]
fn only_database_looking_files_count_as_sqlite() {
    use crate::ui::welcome::is_sqlite_path;
    for path in ["a.db", "a.sqlite", "a.SQLITE3", "dir/b.db3"] {
        assert!(is_sqlite_path(std::path::Path::new(path)), "{path}");
    }
    for path in ["a.sql", "a", "a.csv", "db"] {
        assert!(!is_sqlite_path(std::path::Path::new(path)), "{path}");
    }
}

#[gpui_kit::test]
fn arrows_move_the_highlight_and_enter_connects_to_it(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let first = runtime::block_on(TempDatabase::new());
    let second = runtime::block_on(TempDatabase::new());
    let alpha = ConnectionConfig {
        name: "alpha orders".into(),
        ..first.config()
    };
    let beta = ConnectionConfig {
        name: "beta orders".into(),
        ..second.config()
    };
    let welcome = launcher_with(cx, &handle, vec![alpha.clone(), beta.clone()]);

    // The first match is highlighted from the start.
    let highlighted = |cx: &mut TestAppContext| {
        welcome.update(cx, |welcome, cx| welcome.highlighted_for_test(cx))
    };
    assert_eq!(highlighted(cx), Some(alpha.id));

    press_workspace(cx, &handle, "down");
    assert_eq!(highlighted(cx), Some(beta.id));
    // The end of the list holds it there.
    press_workspace(cx, &handle, "down");
    assert_eq!(highlighted(cx), Some(beta.id));
    press_workspace(cx, &handle, "up");
    assert_eq!(highlighted(cx), Some(alpha.id));

    // Typing narrows the cards and puts the highlight on the best match.
    press_workspace(cx, &handle, "down");
    type_into_workspace(cx, &handle, "beta");
    assert_eq!(highlighted(cx), Some(beta.id));

    press_workspace(cx, &handle, "enter");
    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("Enter should connect to the highlighted card");
    assert_eq!(
        session.read_with(cx, |session, _| session.connection().config.id),
        beta.id
    );
}

#[gpui_kit::test]
fn enter_with_no_match_does_nothing(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let database = runtime::block_on(TempDatabase::new());
    let welcome = launcher_with(cx, &handle, vec![database.config()]);

    type_into_workspace(cx, &handle, "nothing like it");
    assert_eq!(
        welcome.update(cx, |welcome, cx| welcome.highlighted_for_test(cx)),
        None
    );
    press_workspace(cx, &handle, "enter");
    assert!(
        handle
            .update(cx, |workspace, _, _| workspace.active_session_for_test())
            .unwrap()
            .is_none()
    );
}

#[gpui_kit::test]
fn a_connection_attempt_can_be_cancelled_with_no_error(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let database = runtime::block_on(TempDatabase::new());
    let config = database.config();
    let id = config.id;
    let welcome = launcher_with(cx, &handle, vec![config]);

    welcome.update(cx, |welcome, cx| welcome.start_connecting_for_test(id, cx));
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            window.find(format!("cancel-{id}")).visible(),
            "the connecting card should offer to stop"
        );
    })
    .unwrap();

    click_workspace(
        cx,
        &handle,
        gpui_kit::SharedString::from(format!("cancel-{id}")),
    );
    assert_eq!(
        welcome.update(cx, |welcome, _| welcome.connecting_for_test()),
        None
    );
    assert_eq!(
        welcome.update(cx, |welcome, _| welcome.error_for_test()),
        None,
        "a cancel is not a failure"
    );

    // Escape does the same.
    welcome.update(cx, |welcome, cx| welcome.start_connecting_for_test(id, cx));
    press_workspace(cx, &handle, "escape");
    assert_eq!(
        welcome.update(cx, |welcome, _| welcome.connecting_for_test()),
        None
    );
}

#[gpui_kit::test]
fn a_click_on_another_card_replaces_the_attempt_in_flight(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let stuck = runtime::block_on(TempDatabase::new());
    let other = runtime::block_on(TempDatabase::new());
    let stuck = stuck.config();
    let other_config = other.config();
    let welcome = launcher_with(cx, &handle, vec![stuck.clone(), other_config.clone()]);

    welcome.update(cx, |welcome, cx| {
        welcome.start_connecting_for_test(stuck.id, cx)
    });
    click_workspace(
        cx,
        &handle,
        gpui_kit::SharedString::from(format!("connect-{}", other_config.id)),
    );
    let session = handle
        .update(cx, |workspace, _, _| workspace.active_session_for_test())
        .unwrap()
        .expect("the second card should connect, not be ignored");
    assert_eq!(
        session.read_with(cx, |session, _| session.connection().config.id),
        other_config.id
    );
}

#[gpui_kit::test]
fn with_no_keychain_a_card_asks_for_the_ssh_password(cx: &mut TestAppContext) {
    crate::db::store::set_keychain_unavailable_for_test(true);
    let handle = workspace(cx);
    let mut config = ConnectionConfig {
        name: "Orders".into(),
        username: "app".into(),
        host: "db.internal".into(),
        ..ConnectionConfig::new(Engine::Postgres)
    };
    config.ssh.enabled = true;
    config.ssh.auth = crate::db::SshAuth::Password;
    config.ssh.host = "127.0.0.1".into();
    // Nothing listens here, so the connect fails fast.
    config.ssh.port = 1;
    config.ssh.username = "tunnel".into();
    let id = config.id;
    let welcome = launcher_with(cx, &handle, vec![config]);

    click_workspace(
        cx,
        &handle,
        gpui_kit::SharedString::from(format!("connect-{id}")),
    );
    let prompt = welcome
        .update(cx, |welcome, _| welcome.prompt_for_test())
        .expect("a card with no SSH password to use should ask for one");
    let (password, ssh, error, can_remember) =
        prompt.read_with(cx, |prompt, _| prompt.shape_for_test());
    // The database password is not asked for up front: the server may need
    // none, and its refusal is what would ask.
    assert!(!password && ssh);
    assert_eq!(error, None);
    assert!(
        !can_remember,
        "with no keychain there is nowhere to remember it"
    );

    // What it connects with is what was typed; its failure stays in the
    // prompt so the password can be fixed there.
    cx.update_window(handle.window.into(), |_, window, cx| {
        prompt.update(cx, |prompt, cx| {
            prompt.type_for_test(None, Some("secret"), window, cx);
            prompt.submit(cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    let (_, _, error, _) = prompt.read_with(cx, |prompt, _| prompt.shape_for_test());
    assert!(error.is_some(), "the failure belongs in the prompt");
    assert!(
        welcome
            .update(cx, |welcome, _| welcome.prompt_for_test())
            .is_some()
    );
    assert_eq!(
        welcome.update(cx, |welcome, _| welcome.error_for_test()),
        None
    );
    crate::db::store::set_keychain_unavailable_for_test(false);
}

#[gpui_kit::test]
fn with_no_keychain_a_server_card_tries_without_a_password_first(cx: &mut TestAppContext) {
    crate::db::store::set_keychain_unavailable_for_test(true);
    let handle = workspace(cx);
    let config = ConnectionConfig {
        host: "127.0.0.1".into(),
        // Nothing listens here: the failure is not a refused password, so
        // nothing asks for one.
        port: 1,
        ..ConnectionConfig::new(Engine::Postgres)
    };
    let id = config.id;
    let welcome = launcher_with(cx, &handle, vec![config]);

    click_workspace(
        cx,
        &handle,
        gpui_kit::SharedString::from(format!("connect-{id}")),
    );
    assert!(
        welcome
            .update(cx, |welcome, _| welcome.prompt_for_test())
            .is_none()
    );
    assert!(
        welcome
            .update(cx, |welcome, _| welcome.error_for_test())
            .is_some()
    );
    crate::db::store::set_keychain_unavailable_for_test(false);
}

#[gpui_kit::test]
fn a_sqlite_card_never_asks_for_a_password(cx: &mut TestAppContext) {
    crate::db::store::set_keychain_unavailable_for_test(true);
    let handle = workspace(cx);
    let database = runtime::block_on(TempDatabase::new());
    let config = database.config();
    let id = config.id;
    let welcome = launcher_with(cx, &handle, vec![config]);

    click_workspace(
        cx,
        &handle,
        gpui_kit::SharedString::from(format!("connect-{id}")),
    );
    assert!(
        welcome
            .update(cx, |welcome, _| welcome.prompt_for_test())
            .is_none()
    );
    assert!(
        handle
            .update(cx, |workspace, _, _| workspace.active_session_for_test())
            .unwrap()
            .is_some()
    );
    crate::db::store::set_keychain_unavailable_for_test(false);
}

#[gpui_kit::test]
fn a_card_names_a_safety_mode_other_than_the_default(cx: &mut TestAppContext) {
    let handle = workspace(cx);
    let database = runtime::block_on(TempDatabase::new());
    let config = ConnectionConfig {
        safety: SafetyMode::ReadOnly,
        ..database.config()
    };
    let id = config.id;
    let _welcome = launcher_with(cx, &handle, vec![config]);
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        assert!(window.find(format!("safety-{id}")).visible());
    })
    .unwrap();

    // And the session's title bar says so from any of its tabs.
    click_workspace(
        cx,
        &handle,
        gpui_kit::SharedString::from(format!("connect-{id}")),
    );
    cx.update_window(handle.window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        assert!(window.find("title-safety").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_card_that_asks_first_still_replaces_the_attempt_in_flight(cx: &mut TestAppContext) {
    crate::db::store::set_keychain_unavailable_for_test(true);
    let handle = workspace(cx);
    let database = runtime::block_on(TempDatabase::new());
    let stuck = database.config();
    let mut asks = ConnectionConfig::new(Engine::Postgres);
    asks.ssh.enabled = true;
    asks.ssh.auth = crate::db::SshAuth::Password;
    let welcome = launcher_with(cx, &handle, vec![stuck.clone(), asks.clone()]);

    welcome.update(cx, |welcome, cx| {
        welcome.start_connecting_for_test(stuck.id, cx)
    });
    click_workspace(
        cx,
        &handle,
        gpui_kit::SharedString::from(format!("connect-{}", asks.id)),
    );
    assert!(
        welcome
            .update(cx, |welcome, _| welcome.prompt_for_test())
            .is_some()
    );
    assert_eq!(
        welcome.update(cx, |welcome, _| welcome.connecting_for_test()),
        None,
        "the first card's attempt must not open behind the second's prompt"
    );
    crate::db::store::set_keychain_unavailable_for_test(false);
}
