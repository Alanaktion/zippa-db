//! The server's own process list (`pg_stat_activity` /
//! `information_schema.processlist`), with a way to end one. Postgres and
//! MySQL only — SQLite has no server to ask, so this tab is never offered
//! for one.
//!
//! Reuses [`DataGrid`] the same way [`crate::ui::console`] does — the result
//! is a plain `QueryResult`, so a system view is shown exactly like a table's
//! rows. Ending a connection reuses the grid's own row-picking (the
//! checkboxes, `Space`, `Cmd+A`) rather than a bespoke selection of its own:
//! pick the rows, then "End Selected".
//!
//! Auto-refresh re-reads the list on a timer while the tab is on screen. A
//! re-read replaces the rows, which would throw the user's picks away, so a
//! tick is skipped while any row is picked, and while the tab is hidden: a
//! tick only runs if the view has been drawn since the last one.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, FocusHandle, Focusable, SharedString, Task, Window, div};

use crate::db::{Connection, runtime};
use crate::ui::busy::busy_label;
use crate::ui::data_grid::{DataGrid, Scope};

/// The intervals auto-refresh offers, in seconds.
pub const AUTO_REFRESH_INTERVALS: [u64; 5] = [2, 5, 10, 30, 60];
/// The interval picked until the user chooses another.
const DEFAULT_AUTO_REFRESH: u64 = 5;

pub struct ProcessListView {
    connection: Arc<Connection>,
    grid: Entity<DataGrid>,
    loading: bool,
    error: Option<String>,
    notice: Option<String>,
    /// Seconds between auto-refreshes.
    interval: u64,
    /// The timer while auto-refresh is on; dropping it stops it.
    auto_refresh: Option<Task<()>>,
    /// Whether the view has been drawn since the last tick, which is how a
    /// tick tells that the tab is still on screen.
    drawn: bool,
    /// Whether the last tick was skipped because rows are picked, so the
    /// toolbar can say why the list is not moving.
    paused: bool,
}

/// Whether an auto-refresh tick re-reads the list: only for a tab that is
/// on screen, not already reading, and with no rows picked for "End
/// Selected", since a re-read replaces them.
pub(crate) fn tick_refreshes(drawn: bool, loading: bool, picked: bool) -> bool {
    drawn && !loading && !picked
}

impl ProcessListView {
    pub fn new(connection: Arc<Connection>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let grid = cx.new(|cx| {
            let mut grid = DataGrid::new(connection.config.engine, window, cx);
            grid.set_placeholder("No process list to show", cx);
            grid
        });
        let mut this = Self {
            connection,
            grid,
            loading: false,
            error: None,
            notice: None,
            interval: DEFAULT_AUTO_REFRESH,
            auto_refresh: None,
            drawn: false,
            paused: false,
        };
        this.refresh(cx);
        this
    }

    /// Turn auto-refresh on or off.
    pub fn set_auto_refresh(&mut self, on: bool, cx: &mut Context<Self>) {
        self.paused = false;
        self.auto_refresh = on.then(|| self.start_timer(cx));
        cx.notify();
    }

    /// Change the interval, restarting the timer if it is running so the
    /// next tick is a whole new interval away.
    pub fn set_auto_refresh_interval(&mut self, seconds: u64, cx: &mut Context<Self>) {
        self.interval = seconds.max(1);
        if self.auto_refresh.is_some() {
            self.auto_refresh = Some(self.start_timer(cx));
        }
        cx.notify();
    }

    fn start_timer(&self, cx: &mut Context<Self>) -> Task<()> {
        let interval = Duration::from_secs(self.interval);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let Ok(()) = this.update(cx, |this, cx| this.tick(cx)) else {
                    return;
                };
            }
        })
    }

    /// One auto-refresh tick.
    fn tick(&mut self, cx: &mut Context<Self>) {
        let drawn = std::mem::take(&mut self.drawn);
        let picked = self.grid.read(cx).has_picked_rows(cx);
        if self.paused != picked {
            self.paused = picked;
            cx.notify();
        }
        if tick_refreshes(drawn, self.loading, picked) {
            self.reload(true, cx);
        }
    }

    /// Point this view at another connection — a database switch reopens the
    /// pool, so the server it asks moves with it.
    pub fn set_connection(&mut self, connection: Arc<Connection>, cx: &mut Context<Self>) {
        self.connection = connection;
        self.refresh(cx);
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.reload(false, cx);
    }

    /// Re-read the list. A `quiet` read (an auto-refresh tick) keeps the
    /// notice and says nothing while it runs, so the toolbar does not blink
    /// "Loading…" every few seconds.
    fn reload(&mut self, quiet: bool, cx: &mut Context<Self>) {
        self.loading = true;
        if !quiet {
            self.error = None;
            self.notice = None;
            self.grid.update(cx, |grid, cx| grid.set_loading(true, cx));
        }
        cx.notify();

        let connection = self.connection.clone();
        let task = runtime::spawn(async move { connection.processes().await });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.loading = false;
                this.grid.update(cx, |grid, cx| grid.set_loading(false, cx));
                match result {
                    // A row picked while a quiet read ran must not be
                    // dropped under the user; the next tick tries again.
                    Ok(Ok(_)) if quiet && this.grid.read(cx).has_picked_rows(cx) => {}
                    Ok(Ok(result)) => {
                        this.error = None;
                        this.grid.update(cx, |grid, cx| grid.set_result(result, cx));
                    }
                    // Rows from before the failure must not stay pickable:
                    // "End Selected" would act on a list that is out of date.
                    Ok(Err(error)) => {
                        this.error = Some(crate::db::health::describe(&error));
                        this.grid.update(cx, |grid, cx| grid.clear(cx));
                    }
                    Err(_) => this.error = Some("loading the process list was cancelled".into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Ask before ending the picked connections, the way a destructive table
    /// action already does — there is no staging for this, so it asks every
    /// time rather than following the connection's safety mode.
    fn kill_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // One question at a time; the confirm funnels into `run_kill`, which
        // carries the in-flight guard.
        if window.has_active_dialog(cx) {
            return;
        }

        let picked = self.grid.read(cx).snapshot(Scope::Picked, cx);
        let ids: Vec<String> = picked
            .rows
            .iter()
            .filter_map(|row| row.first().cloned().flatten())
            .collect();
        if ids.is_empty() {
            return;
        }

        let count = ids.len();
        let view = cx.entity().downgrade();

        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let ids = ids.clone();

            alert
                .title(if count == 1 {
                    "End this connection?".to_string()
                } else {
                    format!("End {count} connections?")
                })
                .description("Whatever it is running stops immediately; this cannot be undone.")
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("End")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("Cancel")
                        .show_cancel(true),
                )
                .on_ok(move |_, _, cx| {
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |view, cx| view.run_kill(ids.clone(), cx));
                    }
                    true
                })
        });
    }

    fn run_kill(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        // The confirm dialog answers later; a kill started in the meantime
        // wins. `loading` doubles as the busy flag: it disables the toolbar
        // buttons, and the trailing `refresh` clears it when the list lands.
        if self.loading {
            return;
        }
        self.loading = true;
        cx.notify();

        let connection = self.connection.clone();
        let count = ids.len();
        let task = runtime::spawn(async move {
            let mut failed = 0;
            for id in ids {
                if connection.kill_process(&id).await.is_err() {
                    failed += 1;
                }
            }
            failed
        });

        cx.spawn(async move |this, cx| {
            let failed = task.await.unwrap_or(count);
            this.update(cx, |this, cx| {
                // The list is re-read to show who is left, and the outcome
                // set after it: a refresh starts by clearing the notice.
                this.refresh(cx);
                this.notice = Some(if failed == 0 {
                    format!(
                        "Ended {count} connection{}",
                        if count == 1 { "" } else { "s" }
                    )
                } else {
                    format!("Ended {}, {failed} failed", count - failed)
                });
            })
            .ok();
        })
        .detach();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let read_only = self.connection.config.safety.is_read_only();

        h_flex()
            .id("process-list-toolbar")
            .flex_none()
            .px_2()
            .py_1()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().status_bar)
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.loading && self.auto_refresh.is_none() {
                        busy_label("Loading…", cx.theme().muted_foreground).into_any_element()
                    } else if self.auto_refresh.is_some() && self.paused {
                        "Auto-refresh paused while rows are picked".into_any_element()
                    } else {
                        self.notice.clone().unwrap_or_default().into_any_element()
                    }),
            )
            .child(
                Checkbox::new("process-list-auto-refresh")
                    .label("Auto-refresh")
                    .xsmall()
                    .checked(self.auto_refresh.is_some())
                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                        this.set_auto_refresh(*checked, cx)
                    })),
            )
            .child(self.render_interval(cx))
            .when(!read_only, |this| {
                this.child(
                    Button::new("kill-selected-processes")
                        .ghost()
                        .xsmall()
                        .disabled(self.loading)
                        .label("End Selected")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.kill_selected(window, cx)),
                        ),
                )
            })
            .child(
                Button::new(SharedString::from("refresh-process-list"))
                    .ghost()
                    .xsmall()
                    .disabled(self.loading)
                    .label("Refresh")
                    .tooltip("Refresh the process list")
                    .on_click(cx.listener(|this, _, _window, cx| this.refresh(cx))),
            )
    }
}

impl ProcessListView {
    /// The interval picker beside the checkbox. It stays usable with
    /// auto-refresh off, so the interval can be chosen first.
    fn render_interval(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let current = self.interval;
        Button::new("process-list-interval")
            .ghost()
            .xsmall()
            .label(format!("Every {current} s"))
            .accessibility_label(format!("Auto-refresh interval, every {current} seconds"))
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _window, _cx| {
                AUTO_REFRESH_INTERVALS
                    .into_iter()
                    .fold(menu, |menu, seconds| {
                        let view = view.clone();
                        menu.item(
                            PopupMenuItem::new(format!("Every {seconds} s"))
                                .checked(seconds == current)
                                .on_click(move |_, _window, cx| {
                                    view.update(cx, |view, cx| {
                                        view.set_auto_refresh_interval(seconds, cx)
                                    })
                                    .ok();
                                }),
                        )
                    })
            })
    }
}

impl Focusable for ProcessListView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.grid.read(cx).focus_handle(cx)
    }
}

impl Render for ProcessListView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A hidden tab is not drawn, so the next tick knows to skip.
        self.drawn = true;
        v_flex()
            .id("process-list-view")
            .size_full()
            .child(self.render_toolbar(cx))
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(format!("Error: {error}")),
                )
            })
            .child(div().flex_1().min_h_0().child(self.grid.clone()))
    }
}

#[cfg(test)]
impl ProcessListView {
    pub(crate) fn is_auto_refreshing(&self) -> bool {
        self.auto_refresh.is_some()
    }

    pub(crate) fn auto_refresh_interval(&self) -> u64 {
        self.interval
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tick_refreshes_only_a_shown_idle_list_with_nothing_picked() {
        assert!(tick_refreshes(true, false, false));
        assert!(
            !tick_refreshes(false, false, false),
            "a hidden tab is not re-read"
        );
        assert!(
            !tick_refreshes(true, true, false),
            "a read already running is not doubled"
        );
        assert!(
            !tick_refreshes(true, false, true),
            "a re-read would throw the picked rows away"
        );
    }
}
