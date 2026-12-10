//! The object sidebar: the open database's tables and views, the tools for
//! working with the server, and the user's saved queries.
//!
//! Three tabs share it. **Schema** shows the object list and the filter over
//! it, with the commands about the whole schema — a new table, an import, the
//! schema search, the ER diagram, a refresh — behind one `⋯` menu on the
//! list's heading, each named in words beside its shortcut. **Tools** holds
//! the views built on the connection — the ER diagram, the console, the
//! process list, the server variables, the query digest, and the users — as
//! icon rows, since they are destinations rather than actions on the object
//! list. SQLite has no server, so it lists the console and its own
//! maintenance tab instead of the server views. **Saved** lists the queries
//! the user named and kept, across every connection; clicking one opens it in
//! a new query tab. The Saved tab's lower section lists the saved dashboards
//! the same way; clicking one opens it in a dashboard tab and runs it.
//!
//! A tree of databases, schemas, tables, views, functions and the rest would
//! start here, so the list and the filter over it are kept apart from the
//! session that owns them.

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tree::{TreeItem, tree};
use gpui_kit::component::{ActiveTheme, Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{Action, ClipboardItem, Context, Entity, Pixels, SharedString, Window, div, px};
use regex::Regex;

use crate::dashboards::{self, Dashboards};
use crate::db::{DatabaseObject, Engine, ObjectKind, StoredKind, StoredObject};
use crate::saved_queries::{self, SavedQueries};
use crate::ui::busy::skeleton_rows;
use crate::ui::text_filter;

use super::tab::ObjectViewMode;
use super::{
    BackupDatabase, ImportCsv, ImportSqlDump, NewTable, OpenConnectionInfo, OpenConsole, OpenErd,
    OpenHistory, OpenMaintenance, OpenProcessList, OpenQueryDigest, OpenServerVariables,
    OpenUserManagement, Refresh, SearchSchema, Session, Tool,
};

impl Session {
    pub(super) fn on_filter_event(
        &mut self,
        filter: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Change) {
            return;
        }

        let pattern = filter.read(cx).value().trim().to_string();
        self.matcher = compile_filter(&pattern);
        self.rebuild_tree(cx);
        cx.notify();
    }

    /// The objects the filter lets through, in sidebar order.
    pub(super) fn visible_objects(&self) -> Vec<&DatabaseObject> {
        self.objects
            .iter()
            .filter(|object| match &self.matcher {
                Some(matcher) => matcher.is_match(&object.label()),
                None => true,
            })
            .collect()
    }

    /// The functions, procedures and sequences the filter lets through.
    pub(super) fn visible_stored(&self) -> Vec<&StoredObject> {
        self.stored
            .iter()
            .filter(|object| match &self.matcher {
                Some(matcher) => matcher.is_match(&object.label()),
                None => true,
            })
            .collect()
    }

    /// Refill the tree from whatever the filter currently lets through, then
    /// point its selection at the active tab again — new items mean a fresh
    /// [`TreeState`], which forgets which one was selected.
    pub(super) fn rebuild_tree(&mut self, cx: &mut Context<Self>) {
        let mut items = self
            .visible_objects()
            .into_iter()
            .map(|object| TreeItem::new(object.label(), object.label()))
            .collect::<Vec<_>>();

        // One folder per kind, after the tables and only when it has members.
        let stored = self.visible_stored();
        for kind in [
            StoredKind::Function,
            StoredKind::Procedure,
            StoredKind::Sequence,
        ] {
            let children = stored
                .iter()
                .filter(|object| object.kind == kind)
                .map(|object| TreeItem::new(stored_id(object), object.label()))
                .collect::<Vec<_>>();
            if !children.is_empty() {
                let (id, title) = folder(kind);
                items.push(
                    TreeItem::new(id, format!("{title} ({})", children.len()))
                        .expanded(self.matcher.is_some())
                        .children(children),
                );
            }
        }
        self.objects_tree
            .update(cx, |tree, cx| tree.set_items(items, cx));
        self.sync_tree_selection(cx);
    }

    /// Highlight the table the active tab shows, or nothing for a query tab.
    pub(super) fn sync_tree_selection(&mut self, cx: &mut Context<Self>) {
        let label = self
            .active_panel()
            .and_then(|panel| panel.read(cx).object(cx))
            .map(|object| object.label());
        self.objects_tree.update(cx, |tree, cx| {
            let index = label.and_then(|label| tree.index_of(&SharedString::from(label)));
            tree.set_selected_index(index, cx);
        });
    }

    fn render_objects(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let objects = self.visible_objects();
        let filtering = self.matcher.is_some();

        let stored_hidden = self.visible_stored().is_empty();
        let notice = match (
            &self.metadata_error,
            self.objects.is_empty() && self.stored.is_empty(),
            objects.is_empty() && stored_hidden,
        ) {
            (Some(error), _, _) => Some((error.clone(), cx.theme().danger)),
            // Still reading: the skeleton below says so, not an empty result.
            (None, true, _) if self.catalog_loading => None,
            (None, true, _) => Some((
                "No tables, views or routines".to_string(),
                cx.theme().muted_foreground,
            )),
            (None, false, true) => Some((
                "Nothing matches the filter".to_string(),
                cx.theme().muted_foreground,
            )),
            (None, false, false) => None,
        };

        let heading = if filtering {
            format!(
                "TABLES & VIEWS ({}/{})",
                objects.len() + self.visible_stored().len(),
                self.objects.len() + self.stored.len()
            )
        } else {
            "TABLES & VIEWS".to_string()
        };

        let session = cx.entity();
        let menu_session = session.clone();

        v_flex()
            .flex_1()
            .min_h_0()
            .gap_1()
            .child(
                h_flex()
                    .pl_1()
                    .gap_1()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(heading),
                    )
                    .child(self.render_schema_menu(cx)),
            )
            .when_some(notice, |this, (message, color)| {
                this.child(div().px_1().text_xs().text_color(color).child(message))
            })
            .when(
                self.catalog_loading && self.objects.is_empty() && self.stored.is_empty(),
                |this| this.child(skeleton_rows(6)),
            )
            .child(
                div().id("objects").flex_1().min_h_0().child(
                    tree(
                        &self.objects_tree,
                        move |_ix, entry, selected, _window, cx| {
                            session.update(cx, |this, cx| {
                                let label = entry.item().label.clone();
                                if entry.is_folder() {
                                    return ListItem::new(SharedString::from(format!(
                                        "folder-{}",
                                        entry.item().id
                                    )))
                                    .selected(selected)
                                    .map(compact_row)
                                    .child(div().text_sm().truncate().child(label));
                                }
                                if let Some(stored) = this
                                    .stored
                                    .iter()
                                    .find(|object| stored_id(object) == entry.item().id.as_ref())
                                {
                                    return ListItem::new(SharedString::from(format!(
                                        "stored-{}",
                                        entry.item().id
                                    )))
                                    .selected(selected)
                                    .map(compact_row)
                                    .child(div().text_sm().truncate().child(stored.label()));
                                }
                                let object = this
                                    .objects
                                    .iter()
                                    .find(|object| object.label() == label.as_ref())
                                    .cloned();
                                let kind = object.as_ref().map(|object| object.kind);

                                ListItem::new(SharedString::from(format!("object-{label}")))
                                    .selected(selected)
                                    .map(compact_row)
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .gap_2()
                                            .justify_between()
                                            .child(div().text_sm().truncate().child(label.clone()))
                                            .when(kind == Some(ObjectKind::View), |this| {
                                                this.child(
                                                    div()
                                                        .flex_none()
                                                        .text_xs()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child("view"),
                                                )
                                            }),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(object) = object.clone() {
                                            this.open_object(
                                                &object,
                                                ObjectViewMode::Data,
                                                window,
                                                cx,
                                            );
                                        }
                                    }))
                            })
                        },
                    )
                    .context_menu(move |_ix, entry, menu, _window, cx| {
                        let label = entry.item().label.clone();
                        let stored = menu_session
                            .read(cx)
                            .stored
                            .iter()
                            .find(|object| stored_id(object) == entry.item().id.as_ref())
                            .cloned();
                        if let Some(stored) = stored {
                            return menu.item(PopupMenuItem::new("Copy name").on_click(
                                move |_, _window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        stored.name.clone(),
                                    ));
                                },
                            ));
                        }
                        let object = menu_session
                            .read(cx)
                            .objects
                            .iter()
                            .find(|object| object.label() == label.as_ref())
                            .cloned();
                        let Some(object) = object else {
                            return menu;
                        };

                        let open_session = menu_session.clone();
                        let open_object = object.clone();
                        let inspect_session = menu_session.clone();
                        let inspect_object = object.clone();
                        let copy_session = menu_session.clone();
                        let copy_object = object.clone();
                        let show_session = menu_session.clone();
                        let show_object = object.clone();
                        let import_session = menu_session.clone();
                        let is_table = object.kind == ObjectKind::Table;
                        let import_object = object;
                        let new_table_session = menu_session.clone();
                        let read_only = menu_session
                            .read(cx)
                            .connection
                            .config
                            .safety
                            .is_read_only();

                        menu.item(PopupMenuItem::new("Open").on_click(move |_, window, cx| {
                            open_session.update(cx, |this, cx| {
                                this.open_object(&open_object, ObjectViewMode::Data, window, cx);
                            });
                        }))
                        .item(PopupMenuItem::new("Inspect structure").on_click(
                            move |_, window, cx| {
                                inspect_session.update(cx, |this, cx| {
                                    this.open_object(
                                        &inspect_object,
                                        ObjectViewMode::Schema,
                                        window,
                                        cx,
                                    );
                                });
                            },
                        ))
                        .item(PopupMenuItem::new("Copy DDL").on_click(move |_, _, cx| {
                            copy_session.update(cx, |this, cx| {
                                this.copy_ddl(&copy_object, cx);
                            });
                        }))
                        .item(
                            PopupMenuItem::new("Show DDL").on_click(move |_, window, cx| {
                                show_session.update(cx, |this, cx| {
                                    this.open_ddl(&show_object, window, cx);
                                });
                            }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new("Import CSV…")
                                .action(Box::new(ImportCsv))
                                // A view cannot be imported into; a read-only
                                // connection cannot be written to. The item
                                // stays, dimmed, so the menu keeps its shape.
                                .disabled(read_only || !is_table)
                                .on_click(move |_, window, cx| {
                                    import_session.update(cx, |this, cx| {
                                        this.import_csv(Some(import_object.clone()), window, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("New table…")
                                .disabled(read_only)
                                .on_click(move |_, window, cx| {
                                    new_table_session.update(cx, |this, cx| {
                                        this.open_new_table(window, cx);
                                    });
                                }),
                        )
                    })
                    .size_full(),
                ),
            )
    }

    /// The sidebar: the two top tabs, then whichever tab is showing.
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.sidebar_tab {
            SidebarTab::Schema => self.render_schema_tab(cx).into_any_element(),
            SidebarTab::Management => self.render_management_tab(cx).into_any_element(),
            SidebarTab::Saved => self.render_saved_tab(cx).into_any_element(),
        };

        v_flex()
            .id("sidebar")
            .test_support()
            .size_full()
            .p_1()
            .gap_2()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(content)
            .child(self.render_sidebar_tabs(cx))
    }

    /// The three tabs at the top of the sidebar: the object list, the
    /// server tools, and the saved queries. A segmented bar reads as a
    /// section switch rather than a strip of document tabs, which is what
    /// these are. The sidebar is resizable, so when it gets too narrow for
    /// the labels they collapse to icons.
    fn render_sidebar_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self
            .columns
            .read(cx)
            .sizes()
            .first()
            .copied()
            .unwrap_or(px(super::SIDEBAR_WIDTH));
        let icons_only = sidebar_tabs_collapsed(width);

        let mut bar = TabBar::new("sidebar-tabs")
            .segmented()
            .small()
            .text_sm()
            .selected_index(self.sidebar_tab.index())
            .on_click(cx.listener(|this, index: &usize, _window, cx| {
                let tab = SidebarTab::from_index(*index);
                if this.sidebar_tab != tab {
                    this.sidebar_tab = tab;
                    cx.notify();
                }
            }));
        for tab in [
            SidebarTab::Schema,
            SidebarTab::Management,
            SidebarTab::Saved,
        ] {
            let label = tab.label();
            let item = Tab::new().flex_1().aria_label(label);
            bar = bar.child(if icons_only {
                item.icon(Icon::new(tab.icon()))
            } else {
                item.label(label)
            });
        }
        bar
    }

    /// The Schema tab: the filter with its two inline actions, then the list of
    /// tables, views and routines the filter lets through.
    fn render_schema_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(self.render_object_filter(cx))
            .child(self.render_objects(cx))
    }

    /// The filter box, the whole width of the sidebar: the commands that
    /// used to crowd its line are on the list heading's menu below it.
    fn render_object_filter(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        Input::new(&self.filter)
            .id("object-filter")
            .small()
            .cleanable(true)
            .w_full()
    }

    /// The list heading's `⋯` menu: the commands about the schema as a
    /// whole. Clicks rather than dispatched actions, the way the title bar's
    /// menus work, so each one reaches this session whatever has the focus;
    /// each still names its action, so the menu shows the shortcut.
    fn render_schema_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let session = cx.entity().downgrade();
        let read_only = self.connection.config.safety.is_read_only();
        // Computed up here, like `read_only`: the menu closure outlives
        // this render, so it cannot borrow `self` for the engine.
        let sqlite = self.connection.config.engine == Engine::Sqlite;

        Button::new("schema-actions")
            .ghost()
            .xsmall()
            .icon(IconName::Ellipsis)
            .accessibility_label("Schema actions")
            .dropdown_menu(move |menu, _window, _cx| {
                let item = |label: &'static str,
                            action: Box<dyn Action>,
                            run: fn(&mut Session, &mut Window, &mut Context<Session>)| {
                    let session = session.clone();
                    PopupMenuItem::new(label)
                        .action(action)
                        .on_click(move |_, window, cx| {
                            session
                                .update(cx, |session, cx| run(session, window, cx))
                                .ok();
                        })
                };
                menu.item(
                    item("New Table…", Box::new(NewTable), |this, window, cx| {
                        this.open_new_table(window, cx)
                    })
                    // A read-only connection cannot create one; the item
                    // stays, dimmed, so the menu does not change shape.
                    .disabled(read_only),
                )
                .item(item(
                    "Import SQL Dump…",
                    Box::new(ImportSqlDump),
                    |this, _window, cx| this.import_dump(cx),
                ))
                .item(
                    item("Import CSV…", Box::new(ImportCsv), |this, window, cx| {
                        this.import_csv(None, window, cx)
                    })
                    .disabled(read_only),
                )
                .item(
                    item(
                        "Back Up Database…",
                        Box::new(BackupDatabase),
                        |this, window, cx| this.open_backup_dialog(window, cx),
                    )
                    // SQLite has no dump tool; the item stays, dimmed, so
                    // the menu does not change shape.
                    .disabled(sqlite),
                )
                .separator()
                .item(item(
                    "Search Schema…",
                    Box::new(SearchSchema),
                    |_this, window, cx| {
                        let session = cx.entity();
                        let _ = crate::ui::schema_search::open(session, window, cx);
                    },
                ))
                .item(item("ER Diagram", Box::new(OpenErd), |this, window, cx| {
                    this.open_tool(Tool::Erd, window, cx);
                }))
                .separator()
                .item(item("Refresh", Box::new(Refresh), |this, _window, cx| {
                    this.refresh(cx)
                }))
            })
    }

    /// The Tools tab: the connection's own tools as icon rows, since each
    /// opens a view rather than acting on an object. SQLite has no server to
    /// ask, so it gets the console and its own maintenance tab instead of the
    /// server views.
    fn render_management_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let server = self.connection.config.engine != Engine::Sqlite;

        v_flex()
            .flex_1()
            .min_h_0()
            .gap_1()
            .child(
                tool_row(
                    "open-connection-info",
                    IconName::Database,
                    "Connection Info",
                    "This connection's engine, version, database, and size",
                    &OpenConnectionInfo,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_tool(Tool::ConnectionInfo, window, cx);
                })),
            )
            .child(
                tool_row(
                    "open-erd",
                    IconName::Network,
                    "ER diagram",
                    "The tables and the foreign keys between them",
                    &OpenErd,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_tool(Tool::Erd, window, cx);
                })),
            )
            .child(
                tool_row(
                    "open-console",
                    IconName::SquareTerminal,
                    "Console",
                    "Every statement this connection has sent",
                    &OpenConsole,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_tool(Tool::Console, window, cx);
                })),
            )
            .child(
                tool_row(
                    "open-history",
                    IconName::Clock,
                    "Query History",
                    "What you ran from query tabs, kept per connection",
                    &OpenHistory,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_tool(Tool::History, window, cx);
                })),
            )
            .when(!server, |this| {
                this.child(
                    tool_row(
                        "open-maintenance",
                        IconName::Wrench,
                        "Maintenance",
                        "Integrity checks, optimize, vacuum",
                        &OpenMaintenance,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_tool(Tool::Maintenance, window, cx);
                    })),
                )
            })
            .when(server, |this| {
                this.child(
                    tool_row(
                        "open-process-list",
                        IconName::Activity,
                        "Processes",
                        "Who is connected and what they're doing right now",
                        &OpenProcessList,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_tool(Tool::Processes, window, cx);
                    })),
                )
                .child(
                    tool_row(
                        "open-server-variables",
                        IconName::SlidersHorizontal,
                        "Variables",
                        "The server's own configuration",
                        &OpenServerVariables,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_tool(Tool::Variables, window, cx);
                    })),
                )
                .child(
                    tool_row(
                        "open-query-digest",
                        IconName::Gauge,
                        "Query digest",
                        "Slow and frequent statements, ranked by mean time",
                        &OpenQueryDigest,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_tool(Tool::Digest, window, cx);
                    })),
                )
                .child(
                    tool_row(
                        "open-user-management",
                        IconName::Users,
                        "Users",
                        "Server users and roles: create, password, drop",
                        &OpenUserManagement,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_tool(Tool::Users, window, cx);
                    })),
                )
            })
    }

    /// The Saved tab: the queries the user named and kept, from the app's one
    /// list (the session observes it, so a save or delete from any window
    /// shows up on the next paint). Clicking a row opens it in a query tab
    /// tied to it — or brings that tab back — so saving the tab updates the
    /// query in place; the × forgets it.
    fn render_saved_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let queries = SavedQueries::get(cx).to_vec();
        let error = SavedQueries::error(cx);
        let dashboards = Dashboards::get(cx).to_vec();
        let dashboard_error = Dashboards::error(cx);

        v_flex()
            .flex_1()
            .min_h_0()
            .gap_1()
            .child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("SAVED QUERIES"),
            )
            .when_some(error, |this, error| {
                this.child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(format!("Error: {error}")),
                )
            })
            .when(queries.is_empty(), |this| {
                this.child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("No saved queries yet — save one from a query tab."),
                )
            })
            .child(
                div()
                    .id("saved-queries")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(queries.into_iter().enumerate().map(|(ix, query)| {
                        let row_name = query.name.clone();
                        let row_sql = query.sql.clone();
                        let delete_name = row_name.clone();
                        let first_line = query
                            .sql
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .trim()
                            .to_string();

                        ListItem::new(("saved-query", ix))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .justify_between()
                                    .child(
                                        v_flex()
                                            .min_w_0()
                                            .flex_1()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .truncate()
                                                    .child(row_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .truncate()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(first_line),
                                            ),
                                    )
                                    .child(
                                        Button::new(("saved-delete", ix))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::X)
                                            .accessibility_label(format!(
                                                "Delete saved query {row_name}"
                                            ))
                                            .tooltip(format!("Delete {row_name}"))
                                            .on_click(move |_, _window, cx| {
                                                saved_queries::remove(&delete_name, cx);
                                                // The row itself opens the query on click; a
                                                // delete must not bubble up to it.
                                                cx.stop_propagation();
                                            }),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_saved_query(
                                    row_name.clone(),
                                    row_sql.clone(),
                                    window,
                                    cx,
                                );
                            }))
                    })),
            )
            .child(
                div()
                    .px_1()
                    .pt_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("DASHBOARDS"),
            )
            .when_some(dashboard_error, |this, error| {
                this.child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(format!("Error: {error}")),
                )
            })
            .when(dashboards.is_empty(), |this| {
                this.child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("No dashboards yet — create one below."),
                )
            })
            .child(
                div()
                    .id("dashboards")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(dashboards.into_iter().enumerate().map(|(ix, dashboard)| {
                        let row_name = dashboard.name.clone();
                        let delete_name = row_name.clone();
                        let count = dashboard.widgets.len();
                        ListItem::new(("dashboard", ix))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .justify_between()
                                    .child(
                                        v_flex()
                                            .min_w_0()
                                            .flex_1()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .truncate()
                                                    .child(row_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .truncate()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(format!(
                                                        "{} widget{}",
                                                        count,
                                                        if count == 1 { "" } else { "s" }
                                                    )),
                                            ),
                                    )
                                    .child(
                                        Button::new(("dashboard-delete", ix))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::X)
                                            .accessibility_label(format!(
                                                "Delete dashboard {row_name}"
                                            ))
                                            .tooltip(format!("Delete {row_name}"))
                                            .on_click(move |_, _window, cx| {
                                                dashboards::remove(&delete_name, cx);
                                                // The row itself opens the dashboard on click; a
                                                // delete must not bubble up to it.
                                                cx.stop_propagation();
                                            }),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_dashboard(row_name.clone(), window, cx);
                            }))
                    })),
            )
            .child(
                Button::new("new-dashboard")
                    .ghost()
                    .small()
                    .label("New dashboard…")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_new_dashboard_dialog(window, cx)
                    })),
            )
    }
}

/// The object list's row density: a sidebar of names is scanned, not read,
/// so the rows take the compact padding a table row would rather than the
/// list's default, and twice as many fit.
fn compact_row(item: ListItem) -> ListItem {
    item.py_0().px_2().text_sm()
}

/// One tool row in the Tools tab.
///
/// The icon sits in a fixed slot before the label so the labels line up down
/// the panel; the label is left-aligned rather than centred the way a `Button`
/// lays its own content out, because these are navigation destinations read as
/// a list. The tooltip carries the action's shortcut.
fn tool_row(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    tooltip: &'static str,
    action: &dyn Action,
) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .accessibility_label(label)
        .tooltip_with_action(tooltip, action, Some("Session"))
        .child(
            h_flex()
                .w_full()
                .gap_2()
                .child(Icon::new(icon).small())
                .child(div().min_w_0().truncate().child(label)),
        )
}

/// Which of the sidebar's three tabs is showing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarTab {
    /// The object list: tables, views and routines, with the filter over it.
    Schema,
    /// The DBA-facing tools built on this connection.
    Management,
    /// The queries the user saved by name, across every connection.
    Saved,
}

impl SidebarTab {
    /// The tab's position in the tab bar.
    fn index(self) -> usize {
        match self {
            SidebarTab::Schema => 0,
            SidebarTab::Management => 1,
            SidebarTab::Saved => 2,
        }
    }

    /// The tab's label, shown when the sidebar is wide enough — and always
    /// the accessible name, so the icon-only tabs still announce themselves.
    fn label(self) -> &'static str {
        match self {
            SidebarTab::Schema => "Schema",
            SidebarTab::Management => "Tools",
            SidebarTab::Saved => "Saved",
        }
    }

    /// The icon the tab collapses to when the sidebar is too narrow for
    /// its label.
    fn icon(self) -> IconName {
        match self {
            SidebarTab::Schema => IconName::Database,
            SidebarTab::Management => IconName::ServerCog,
            SidebarTab::Saved => IconName::Bookmark,
        }
    }

    /// The tab a click on `index` selects; anything past the last named tab is
    /// the last one, so a click can never land on nothing.
    fn from_index(index: usize) -> Self {
        match index {
            0 => SidebarTab::Schema,
            1 => SidebarTab::Management,
            _ => SidebarTab::Saved,
        }
    }
}

/// The sidebar width below which the Schema/Management/Saved tabs show
/// icons instead of labels: the three labels no longer fit side by side.
const SIDEBAR_TAB_ICON_BREAKPOINT: f32 = 260.;

/// Whether the sidebar's tabs collapse to icons at `width`.
fn sidebar_tabs_collapsed(width: Pixels) -> bool {
    width < px(SIDEBAR_TAB_ICON_BREAKPOINT)
}

/// A tree id for a function, procedure or sequence, which cannot collide with
/// the plain label a table or view uses.
fn stored_id(object: &StoredObject) -> String {
    let (id, _) = folder(object.kind);
    format!("{id}:{}", object.label())
}

/// The folder a kind is listed under: its tree id and its title.
fn folder(kind: StoredKind) -> (&'static str, &'static str) {
    match kind {
        StoredKind::Function => ("folder:functions", "Functions"),
        StoredKind::Procedure => ("folder:procedures", "Procedures"),
        StoredKind::Sequence => ("folder:sequences", "Sequences"),
    }
}

/// Turn the filter box's text into a matcher; see [`text_filter::compile`].
pub(super) fn compile_filter(pattern: &str) -> Option<Regex> {
    text_filter::compile(pattern)
}
