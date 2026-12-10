//! Root view: every open connection in a tab of its own.
//!
//! A tab holds either the connection manager or an open session. Connecting
//! turns the tab it was opened from into that session and disconnecting turns
//! it back, so a connection is always somewhere on the bar rather than
//! replacing what the window was showing. The window keeps at least one tab,
//! the way the session keeps at least one editor. The bar only takes a row of
//! the window once there is more than one tab to choose between; a lone
//! connection is closed from its shortcut or the File menu.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::base::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::menu::{AppMenuBar, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tab::{Tab, TabBar, TabVariant};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable, Size, TitleBar, WindowExt, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, EntityId, FocusHandle, Hsla, MouseButton,
    Pixels, SharedString, Window, actions, div, px,
};

use crate::crash_log;
use crate::diagnostics::CopyDiagnostics;
use crate::menu::Quit;

use crate::db::{Connection, TagColor, runtime, store};
use crate::settings;
use crate::ui::layout;
use crate::ui::session::{
    Disconnect, QuickSwitcher, Reconnect, SearchSchema, Session, SessionEvent, UploadFile,
};
use crate::ui::shortcuts_dialog::{self, ShowShortcuts};
use crate::ui::value_dialog::{self, Dismissed, ValueView};
use crate::ui::welcome::{SavedConnections, Welcome, WelcomeEvent};
use crate::workspace_state::{self, SessionState, WindowPlacement, WorkspaceState};

/// The value dialog is a reading pane rather than a prompt, so it is wider
/// and taller than a dialog's default.
const VALUE_DIALOG_WIDTH: Pixels = px(640.);
const VALUE_DIALOG_HEIGHT: Pixels = px(416.);

actions!(
    zippa_db,
    [
        NewConnection,
        OpenSqliteFile,
        CloseConnection,
        NextConnection,
        PreviousConnection,
        MoveConnectionLeft,
        MoveConnectionRight
    ]
);

/// A connection tab being dragged along the bar to a new place. Named by the
/// entity its tab holds rather than by index, so a drop is resolved against
/// the bar as it is when the button is released.
#[derive(Clone)]
struct DraggedConnectionTab {
    tab: EntityId,
    title: SharedString,
}

impl Render for DraggedConnectionTab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("dragged-connection-tab")
            .cursor_grabbing()
            .px_3()
            .py_1()
            .max_w(px(240.))
            .truncate()
            .text_sm()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.title.clone())
    }
}

/// What a tab holds: the connection manager, or a connection that is open.
enum TabContent {
    Connect(Entity<Welcome>),
    Session(Entity<Session>),
}

impl TabContent {
    /// The entity this tab shows, which stays the same while the tab moves.
    fn entity_id(&self) -> EntityId {
        match self {
            Self::Connect(welcome) => welcome.entity_id(),
            Self::Session(session) => session.entity_id(),
        }
    }

    fn title(&self, cx: &App) -> SharedString {
        match self {
            Self::Connect(_) => "New connection".into(),
            Self::Session(session) => session.read(cx).connection().config.display_name().into(),
        }
    }

    /// The mark a tab leads with: the engine's own logo for a connection, so
    /// the target is told at a glance.
    ///
    /// The manager is not a connection and is not on a database, so it is not
    /// an engine that decides its icon — but it takes the slot all the same, so
    /// every tab's name starts at one spine.
    fn icon(&self, cx: &App) -> Icon {
        match self {
            Self::Connect(_) => Icon::new(IconName::Plus),
            Self::Session(session) => {
                crate::ui::engine_icon(session.read(cx).connection().config.engine)
            }
        }
    }

    /// The engine's own accent, so tabs for different engines are told apart
    /// without reading the target string.
    fn icon_color(&self, cx: &App) -> Option<Hsla> {
        match self {
            Self::Connect(_) => None,
            Self::Session(session) => Some(crate::ui::engine_color(
                session.read(cx).connection().config.engine,
                cx,
            )),
        }
    }

    /// The connection's colour, if it has one.
    fn color(&self, cx: &App) -> Option<TagColor> {
        match self {
            Self::Connect(_) => None,
            Self::Session(session) => session.read(cx).connection().config.color,
        }
    }

    /// The database the session is on, named the way a tab wants it.
    ///
    /// A file-based engine is one database, and that database is the file, so
    /// the tab shows the file's name rather than its whole path — the same
    /// short form the database picker uses.
    fn database(&self, cx: &App) -> Option<String> {
        let Self::Session(session) = self else {
            return None;
        };
        let connection = session.read(cx).connection();
        Some(match connection.config.engine.is_file_based() {
            true => crate::db::file_name(connection.database()),
            false => connection.database().to_string(),
        })
    }

    /// The database line a tab should draw, kept only when it says something the
    /// name does not.
    ///
    /// An unnamed SQLite connection takes the file's name as its own, so the
    /// tab would otherwise read the same name twice.
    fn database_line(&self, cx: &App) -> Option<String> {
        let database = self.database(cx)?;
        (database.as_str() != self.title(cx).as_str()).then_some(database)
    }

    /// Name, colour and database in one line, for a screen reader. The label below
    /// is drawn as an icon beside two stacked lines, so it carries no text of
    /// its own for a name to come from.
    fn aria_label(&self, cx: &App) -> SharedString {
        let mut label = self.title(cx).to_string();
        if let Some(color) = self.color(cx) {
            label.push_str(" · ");
            label.push_str(color.label());
        }
        if let Some(database) = self.database_line(cx) {
            label.push_str(" · ");
            label.push_str(&database);
        }
        if let Self::Session(session) = self
            && let Some(mode) =
                crate::ui::safety::badge_label(session.read(cx).connection().config.safety)
        {
            label.push_str(" · ");
            label.push_str(mode);
        }
        label.into()
    }

    /// The tab's contents: the engine icon beside the name, with the database
    /// it is on beneath it for a connection.
    ///
    /// The name keeps the tab's own colour and the database sits muted and a
    /// step smaller underneath, so a bar of connections is scanned by name and
    /// the database is read when it matters. The manager is neither a
    /// connection nor on a database, so it is its icon and its name alone.
    fn content(&self, cx: &App) -> AnyElement {
        let icon = {
            let icon = self.icon(cx);
            match self.icon_color(cx) {
                Some(color) => icon.text_color(color),
                None => icon,
            }
        };

        let label = match self {
            Self::Connect(_) => v_flex().min_w_0().child(self.title(cx)),
            Self::Session(_) => {
                let title = div().min_w_0().truncate().child(self.title(cx)).text_sm();

                // The same dot the title bar draws beside the name, so the
                // colour reads without relying on the faint tab tint alone.
                let name = h_flex()
                    .gap_1p5()
                    .min_w_0()
                    .child(title)
                    .when_some(self.color(cx), |this, color| {
                        this.child(crate::ui::color_dot(color, cx))
                    });

                // The database is secondary to the name, so it sits muted and
                // a step smaller underneath it.
                let database = self.database_line(cx).map(|database| {
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(database)
                });

                // The tab's inner height is fixed in pixels by the kit, so
                // zoomed in, two lines no longer fit: the database moves up
                // beside the name instead.
                if settings::Settings::global(cx).zoom > settings::DEFAULT_ZOOM {
                    h_flex().gap_2().min_w_0().child(name).children(database)
                } else {
                    v_flex().min_w_0().child(name).children(database)
                }
            }
        };

        h_flex()
            .gap_2()
            .min_w_0()
            .child(icon)
            .child(label)
            .into_any_element()
    }
}

pub struct Workspace {
    tabs: Vec<TabContent>,
    active: usize,
    /// The value dialog, while one is open over the window.
    value: Option<Entity<ValueView>>,
    /// Held by the window itself, so the connection shortcuts answer even when
    /// nothing inside a tab has the caret.
    focus: FocusHandle,
    /// The application menu bar on Linux and Windows, where there is no
    /// native one (see `menu.rs`), drawn at the leading edge of the title
    /// bar. Created but never rendered on macOS.
    menu_bar: Entity<AppMenuBar>,
    /// Tabs a startup restore is reconnecting, keyed by the connection manager
    /// that is connecting them. Their contents are kept here until the session
    /// exists, so a failed reconnect does not erase the user's tabs.
    pending: HashMap<EntityId, SessionState>,
    /// The snapshot last written, so an unchanged one is not written again.
    last_saved: Option<WorkspaceState>,
    /// Where the window is, as last reported; `None` until it first moves
    /// or resizes when nothing was saved.
    placement: Option<WindowPlacement>,
}

impl Workspace {
    /// The workspace `state` describes; `main` reads it before the window
    /// opens, since the window's own bounds come from it too.
    pub fn new(state: WorkspaceState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(state, window, cx)
    }

    /// Build a workspace, restoring `state`'s tabs into it.
    fn build(state: WorkspaceState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The window knows the system appearance more reliably than the app
        // does on Linux, and it is the only thing that hears about a change.
        settings::follow_system_appearance(window, cx);
        window
            .observe_window_appearance(settings::follow_system_appearance)
            .detach();

        let focus = cx.focus_handle();
        focus.focus(window, cx);

        // The splits are read by every session as it draws, so they are in
        // place before the first one is restored.
        layout::init(state.layout, cx);
        // Recorded as the window moves and resizes, and written at the next
        // checkpoint (or the quit-time flush) rather than on every step of a
        // drag.
        cx.observe_window_bounds(window, |this, window, _| {
            this.placement = Some(layout::placement(window.window_bounds()));
        })
        .detach();

        let mut workspace = Self {
            tabs: Vec::new(),
            active: 0,
            value: None,
            focus,
            menu_bar: AppMenuBar::new(cx),
            pending: HashMap::new(),
            last_saved: None,
            placement: state.window,
        };
        workspace.restore_tabs(state, window, cx);
        workspace
    }

    /// If the last run crashed, say so once. Either answer clears the
    /// report, so it is not shown again; "Copy report" puts the whole
    /// thing, backtrace included, on the clipboard for a bug report.
    ///
    /// This needs the window's root layer, so it runs after the window is
    /// open, not during the build.
    pub(crate) fn report_crash(window: &mut Window, cx: &mut App) {
        let Ok(Some(report)) = crash_log::pending() else {
            return;
        };
        // Keep the sanitized metadata for Copy Diagnostics: both dialog
        // buttons clear the log, and without this the command would
        // report "No crash recorded." for the crash the user just saw.
        crate::diagnostics::remember(&report);
        let summary = crash_log::summary(&report);
        let report = Rc::new(report);
        window.open_alert_dialog(cx, move |alert, _, _| {
            let report = Rc::clone(&report);
            alert
                .title("Zippa DB crashed")
                .description(format!(
                    "The last session ended in a crash:\n\n{summary}\n\nCopy the full report to send it with a bug report."
                ))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Copy report")
                        .cancel_text("Dismiss")
                        .show_cancel(true),
                )
                .on_ok(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(report.to_string()));
                    crash_log::clear();
                    true
                })
                .on_cancel(move |_, _, _| {
                    crash_log::clear();
                    true
                })
        });
    }

    /// Reopen every connection the last session had, then let each turn its
    /// tab into a session and restore its own tabs.
    ///
    /// Nothing is restored synchronously: a connection has to be opened first,
    /// and that follows the same path a manual connect does.
    fn restore_tabs(&mut self, state: WorkspaceState, window: &mut Window, cx: &mut Context<Self>) {
        let connections = if state.sessions.is_empty() {
            Vec::new()
        } else {
            // The launchers' own list, so a file that cannot be read is
            // reported once, by the first of them.
            SavedConnections::get(cx).to_vec()
        };

        let mut active = 0;
        for (index, session) in state.sessions.into_iter().enumerate() {
            // A connection deleted since the file was written is skipped.
            if !connections
                .iter()
                .any(|config| config.id == session.connection)
            {
                continue;
            }

            let welcome = Self::welcome(window, cx);
            self.pending.insert(welcome.entity_id(), session.clone());
            welcome.update(cx, |welcome, cx| {
                welcome.open(session.connection, window, cx)
            });
            if index == state.active {
                active = self.tabs.len();
            }
            self.tabs.push(TabContent::Connect(welcome));
        }

        if self.tabs.is_empty() {
            // Nothing to restore: the window opens on the connection manager.
            self.open_connect_tab(window, cx);
            return;
        }

        self.active = active.min(self.tabs.len() - 1);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Add a tab showing the connection manager and make it active.
    fn open_connect_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<Welcome> {
        let welcome = Self::welcome(window, cx);
        self.tabs.push(TabContent::Connect(welcome.clone()));
        self.active = self.tabs.len() - 1;
        self.focus_active(window, cx);
        self.save_state(cx);
        cx.notify();
        welcome
    }

    fn welcome(window: &mut Window, cx: &mut Context<Self>) -> Entity<Welcome> {
        let welcome = cx.new(|cx| Welcome::new(window, cx));
        cx.subscribe_in(&welcome, window, Self::on_welcome_event)
            .detach();
        welcome
    }

    /// Tell each session whether it is the one shown, so a failure in a
    /// session behind another tab still raises a toast. Only a change is
    /// written, and nothing here asks for another frame.
    fn sync_front(&self, cx: &mut App) {
        for (index, tab) in self.tabs.iter().enumerate() {
            if let TabContent::Session(session) = tab {
                let in_front = index == self.active;
                if session.read(cx).is_in_front_tab() != in_front {
                    session.update(cx, |session, _| session.set_in_front(in_front));
                }
            }
        }
    }

    fn activate_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() || index == self.active {
            return;
        }

        self.active = index;
        // Now, not at the next draw, so a failure landing in between is
        // judged against the tab actually shown.
        self.sync_front(cx);
        self.focus_active(window, cx);
        self.save_state(cx);
        cx.notify();
    }

    /// Put the caret in the session being shown, so its shortcuts work without
    /// clicking into it first.
    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.get(self.active) {
            Some(TabContent::Session(session)) => {
                let session = session.clone();
                session.update(cx, |session, cx| session.focus(window, cx));
            }
            // The launcher puts the caret in its search box when there is
            // something to search; focus left behind in a hidden tab would
            // keep answering keystrokes.
            Some(TabContent::Connect(welcome)) => {
                let welcome = welcome.clone();
                welcome.update(cx, |welcome, cx| welcome.focus(window, cx));
            }
            _ => self.focus.focus(window, cx),
        }
    }

    /// Close a tab, asking first if it holds a connection with unsaved
    /// changes in one of its own tabs.
    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }

        if let TabContent::Session(session) = &self.tabs[index]
            && let Some(warning) = session.read(cx).leave_warning(cx)
        {
            self.confirm_close_tab(session.clone(), warning, window, cx);
            return;
        }

        self.close_tab_now(index, window, cx);
    }

    /// Ask before throwing away a connection's unsaved tabs; closes it on
    /// confirmation, by whatever index it still holds by then.
    fn confirm_close_tab(
        &mut self,
        session: Entity<Session>,
        (title, warning): (&'static str, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.entity().downgrade();

        window.open_alert_dialog(cx, move |alert, _, _| {
            let workspace = workspace.clone();
            let session = session.clone();
            alert
                .title(title)
                .description(format!("{warning} Close it anyway?"))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Close Anyway")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("Keep Open")
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    if let Some(workspace) = workspace.upgrade() {
                        workspace.update(cx, |this, cx| {
                            if let Some(index) = this.tab_of(
                                |tab| matches!(tab, TabContent::Session(open) if open == &session),
                            ) {
                                this.close_tab_now(index, window, cx);
                            }
                        });
                    }
                    true
                })
        });
    }

    /// Replace a session's tab with a fresh connection manager, the way the
    /// Disconnect action does. The caller has already decided any
    /// unsaved work in the session's tabs does not matter.
    fn disconnect(
        &mut self,
        session: Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) =
            self.tab_of(|tab| matches!(tab, TabContent::Session(open) if open == &session))
        else {
            return;
        };

        session.update(cx, |session, cx| session.stop_runs(cx));
        close(session.read(cx).connection());
        // Disconnecting keeps the tab, so another connection can be opened
        // from where the last one was.
        self.tabs[index] = TabContent::Connect(Self::welcome(window, cx));
        self.focus_active(window, cx);
        self.save_state(cx);
        cx.notify();
    }

    /// Ask before disconnecting a connection whose own tabs hold unsaved
    /// changes; disconnects it on confirmation.
    fn confirm_disconnect(
        &mut self,
        session: Entity<Session>,
        (title, warning): (&'static str, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.entity().downgrade();

        window.open_alert_dialog(cx, move |alert, _, _| {
            let workspace = workspace.clone();
            let session = session.clone();
            alert
                .title(title)
                .description(format!("{warning} Disconnect anyway?"))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Disconnect Anyway")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("Keep Connected")
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    if let Some(workspace) = workspace.upgrade() {
                        workspace.update(cx, |this, cx| {
                            this.disconnect(session.clone(), window, cx);
                        });
                    }
                    true
                })
        });
    }

    /// Remove a tab outright; the caller has already decided any unsaved
    /// changes in it do not matter.
    fn close_tab_now(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }

        if let TabContent::Session(session) = &self.tabs[index] {
            session.update(cx, |session, cx| session.stop_runs(cx));
            close(session.read(cx).connection());
        }
        // A connection manager on its way out has nothing left to restore into.
        if let TabContent::Connect(welcome) = &self.tabs[index] {
            let welcome = welcome.entity_id();
            self.pending.remove(&welcome);
        }
        self.tabs.remove(index);

        if self.tabs.is_empty() {
            // The window always shows something.
            self.open_connect_tab(window, cx);
            return;
        }

        // Closing a tab to the left of the active one shifts it along; the
        // tab the user was looking at stays in front either way.
        if index < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len() - 1);
        self.focus_active(window, cx);
        self.save_state(cx);
        cx.notify();
    }

    fn on_welcome_event(
        &mut self,
        welcome: &Entity<Welcome>,
        event: &WelcomeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let WelcomeEvent::Connected(connection) = event;
        let session = cx.new(|cx| Session::new(connection.clone(), window, cx));
        cx.subscribe_in(&session, window, Self::on_session_event)
            .detach();

        // A startup restore parked this tab's contents here; a manual connect
        // has nothing pending. The connection id is checked because a user who
        // reconnects somewhere else from a failed restore's launcher should not
        // get the old connection's tabs. The entry stays in `pending` until the
        // tab has been swapped, so a checkpoint taken while the tabs are being
        // rebuilt still records them.
        let pending = self.pending.get(&welcome.entity_id()).cloned();
        let mut orphaned = None;
        match pending {
            Some(state) if state.connection == connection.config.id => {
                session.update(cx, |session, cx| session.restore(state, window, cx));
            }
            // The launcher connected somewhere else: the tabs it was holding
            // for the connection that failed move to a launcher of their own,
            // so they are still saved and the user can try that one again.
            Some(state) => orphaned = Some(state),
            None => {}
        }

        // The tab the connection was opened from becomes the connection. Its
        // tab being gone would mean it was closed mid-connect, and the pool is
        // open either way, so it gets a tab of its own instead.
        match self.tab_of(|tab| matches!(tab, TabContent::Connect(open) if open == welcome)) {
            Some(index) => {
                self.tabs[index] = TabContent::Session(session);
                // The tab is already in front: a manual connect is started from
                // the tab showing it, and a restore has already put the saved
                // tab in front. Stepping to whichever connection finished last
                // would lose that, so `active` is left alone.
            }
            None => {
                self.tabs.push(TabContent::Session(session));
                self.active = self.tabs.len() - 1;
            }
        }
        self.pending.remove(&welcome.entity_id());
        if let Some(state) = orphaned {
            let parked = Self::welcome(window, cx);
            self.pending.insert(parked.entity_id(), state);
            self.tabs.push(TabContent::Connect(parked));
        }

        self.focus_active(window, cx);
        self.save_state(cx);
        cx.notify();
    }

    fn on_session_event(
        &mut self,
        session: &Entity<Session>,
        event: &SessionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // Something about the session's tabs changed; the saved state is
            // rewritten at these checkpoints rather than on every keystroke.
            // A tab also draws the connection's name and the database it is on,
            // and a connection changing database is only heard about here, so
            // the bar is redrawn with it.
            SessionEvent::Changed => {
                self.save_state(cx);
                cx.notify();
            }
            SessionEvent::Disconnected => {
                // Disconnecting drops the session and every tab in it, so ask
                // first when any of them holds work that was never written —
                // the same guard closing the tab uses.
                if let Some(warning) = session.read(cx).leave_warning(cx) {
                    self.confirm_disconnect(session.clone(), warning, window, cx);
                    return;
                }
                self.disconnect(session.clone(), window, cx);
            }
        }
    }

    /// The window's tabs as they would be restored.
    ///
    /// Only session tabs are recorded: a blank connection manager is scratch
    /// form state, so it is neither saved nor restored. A manager still holding
    /// a pending restore is recorded from that state, so a failed reconnect
    /// does not erase the user's tabs from the file.
    pub(crate) fn snapshot(&self, cx: &App) -> WorkspaceState {
        let mut sessions = Vec::new();
        let mut active = 0;

        for (index, tab) in self.tabs.iter().enumerate() {
            let state = match tab {
                TabContent::Session(session) => Some(session.read(cx).snapshot(cx)),
                TabContent::Connect(welcome) => self.pending.get(&welcome.entity_id()).cloned(),
            };

            if let Some(state) = state {
                if index == self.active {
                    active = sessions.len();
                }
                sessions.push(state);
            }
        }

        WorkspaceState {
            active,
            sessions,
            window: self.placement,
            layout: layout::current(cx),
            ..WorkspaceState::default()
        }
    }

    /// Write the current state, unless it is what was written last.
    ///
    /// The file is small but the UI thread should not wait on it, so the write
    /// goes to the background.
    fn save_state(&mut self, cx: &mut Context<Self>) {
        let state = self.snapshot(cx);
        if self.last_saved.as_ref() == Some(&state) {
            return;
        }
        self.last_saved = Some(state.clone());

        let ticket = store::ticket();
        let written = state.clone();
        let write = cx.background_spawn(async move { workspace_state::save(&written, ticket) });
        cx.spawn(async move |this, cx| {
            if let Err(error) = write.await {
                eprintln!("could not save the workspace: {error:#}");
                // Forget it was saved, so the next checkpoint tries again
                // rather than skipping a snapshot that never reached the disk.
                this.update(cx, |this, _| {
                    if this.last_saved.as_ref() == Some(&state) {
                        this.last_saved = None;
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// Write the current state now, for the process that is about to end.
    ///
    /// Synchronous on purpose: this is the last chance to record text typed
    /// since the last checkpoint, and a background write would race the
    /// shutdown that is already under way.
    pub(crate) fn flush_state(&mut self, cx: &mut Context<Self>) {
        let state = self.snapshot(cx);
        if self.last_saved.as_ref() == Some(&state) {
            return;
        }
        self.last_saved = Some(state.clone());

        if let Err(error) = workspace_state::save(&state, store::ticket()) {
            eprintln!("could not save the workspace: {error:#}");
        }
    }

    /// Show the value a grid asked for, if one is waiting.
    ///
    /// A cell has no window to build a text box with, so it leaves the value
    /// in a global and the dialog is opened here, where there is one. The
    /// surface is `gpui_kit`'s `Dialog`, so the focus trap and the overlay
    /// that keeps mouse events off the grid behind come with it; the view
    /// this workspace holds is only the body inside it.
    fn take_value_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = value_dialog::take(cx) else {
            return;
        };

        // One value dialog at a time: a second request while one is open must
        // not stack another, or the first view's dismiss would pop the wrong
        // dialog and `value` would point at a closed one. The grid sits behind
        // the modal overlay, so this cannot happen through the UI.
        if self.value.is_some() {
            return;
        }

        let view = cx.new(|cx| ValueView::new(request, window, cx));
        // Saving or dismissing from inside the body closes the dialog from
        // this side; the routes the dialog answers itself (its close button,
        // a press on the overlay) come back through `on_close` below.
        cx.subscribe_in(&view, window, |this, _, _: &Dismissed, window, cx| {
            this.value = None;
            window.close_dialog(cx);
            this.focus_active(window, cx);
            cx.notify();
        })
        .detach();

        let workspace = cx.entity().downgrade();
        let body = view.clone();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let workspace = workspace.clone();
            dialog
                // The body carries its own heading and its own buttons, so
                // the dialog contributes the surface alone.
                .w(VALUE_DIALOG_WIDTH)
                .h(VALUE_DIALOG_HEIGHT)
                .close_button(false)
                // `enter` is the text box's own key and the box is
                // multi-line, so the dialog's keys are left to `ValueDialog`.
                .keyboard(false)
                .on_close(move |_, _window, cx| {
                    workspace
                        .update(cx, |this, cx| {
                            this.value = None;
                            cx.notify();
                        })
                        .ok();
                })
                .child(body.clone())
        });

        view.update(cx, |view, cx| view.focus(window, cx));
        self.value = Some(view);
    }

    fn tab_of(&self, held_by: impl Fn(&TabContent) -> bool) -> Option<usize> {
        self.tabs.iter().position(held_by)
    }

    fn on_new_connection(
        &mut self,
        _: &NewConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_connect_tab(window, cx);
    }

    /// Pick a SQLite file and set up a connection to it, from anywhere: in
    /// the launcher in front if there is one, otherwise in a new one.
    fn on_open_sqlite_file(
        &mut self,
        _: &OpenSqliteFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let welcome = self.connect_tab_for_open(window, cx);
        welcome.update(cx, |welcome, cx| welcome.open_sqlite_file(window, cx));
    }

    /// Open the SQLite file at `path` (a path on the command line, or a file
    /// dropped on the window) in the connection editor, ready to connect.
    pub(crate) fn open_sqlite_path(
        &mut self,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let welcome = self.connect_tab_for_open(window, cx);
        welcome.update(cx, |welcome, cx| welcome.open_sqlite_path(path, window, cx));
    }

    /// The launcher in front, or a new one when a session is.
    fn connect_tab_for_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Welcome> {
        if let Some(TabContent::Connect(welcome)) = self.tabs.get(self.active) {
            return welcome.clone();
        }
        self.open_connect_tab(window, cx)
    }

    fn on_show_shortcuts(
        &mut self,
        _: &ShowShortcuts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        shortcuts_dialog::open(window, cx);
    }

    fn on_copy_diagnostics(
        &mut self,
        _: &CopyDiagnostics,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(crate::diagnostics::collect()));
        crate::ui::notify_info(window, cx, "Copied diagnostics");
    }

    fn on_close_connection(
        &mut self,
        _: &CloseConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tab(self.active, window, cx);
    }

    /// Quit, asking first when a tab has a transaction open: the server
    /// rolls it back when the process goes, which every other way of leaving
    /// a connection asks about. So does a remote SQLite file whose copy holds
    /// changes the SSH host does not have. Unsaved query text needs no
    /// question, since it is kept for the next launch.
    fn on_quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        let sessions = || {
            self.tabs.iter().filter_map(|tab| match tab {
                TabContent::Session(session) => Some(session.read(cx)),
                TabContent::Connect(_) => None,
            })
        };
        let open: usize = sessions()
            .map(|session| session.open_transactions(cx))
            .sum();
        let unuploaded = sessions()
            .filter(|session| session.has_unuploaded_changes())
            .count();
        if open == 0 && unuploaded == 0 {
            cx.quit();
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }

        let mut description = match open {
            0 => String::new(),
            1 => "An open transaction will be rolled back. ".to_string(),
            count => format!("{count} open transactions will be rolled back. "),
        };
        match unuploaded {
            0 => {}
            1 => description.push_str("A file's changes have not been uploaded to its SSH host. "),
            count => description.push_str(&format!(
                "{count} files' changes have not been uploaded to their SSH hosts. "
            )),
        }
        let title = if open > 0 {
            "Open Transaction"
        } else {
            "Changes Not Uploaded"
        };
        window.open_alert_dialog(cx, move |alert, _, _| {
            alert
                .title(title)
                .description(format!("{description}Quit anyway?"))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Quit Anyway")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("Cancel")
                        .show_cancel(true),
                )
                .on_ok(|_, _, cx| {
                    cx.quit();
                    true
                })
        });
    }

    fn on_next_connection(
        &mut self,
        _: &NextConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step(1, window, cx);
    }

    fn on_previous_connection(
        &mut self,
        _: &PreviousConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step(-1, window, cx);
    }

    /// Move `delta` tabs along the bar, wrapping at either end.
    fn step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.tabs.len() as isize;
        if count < 2 {
            return;
        }

        let next = (self.active as isize + delta).rem_euclid(count);
        self.activate_tab(next as usize, window, cx);
    }

    fn on_move_connection_left(
        &mut self,
        _: &MoveConnectionLeft,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(to) = self.active.checked_sub(1) {
            self.move_tab(self.active, to, cx);
        }
    }

    fn on_move_connection_right(
        &mut self,
        _: &MoveConnectionRight,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_tab(self.active, self.active + 1, cx);
    }

    /// Move the tab at `from` so it sits at `to`, the others closing up
    /// behind it. The tab that was showing stays the one showing, wherever
    /// it ends up, and the new order is what the next launch restores.
    fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }

        let active = self.tabs[self.active].entity_id();
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self
            .tabs
            .iter()
            .position(|tab| tab.entity_id() == active)
            .unwrap_or(to);
        self.save_state(cx);
        cx.notify();
    }

    /// A dragged tab let go over the tab at `to`.
    fn drop_tab(&mut self, dragged: &DraggedConnectionTab, to: usize, cx: &mut Context<Self>) {
        if let Some(from) = self.tab_of(|tab| tab.entity_id() == dragged.tab) {
            self.move_tab(from, to, cx);
        }
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = cx.entity().downgrade();

        TabBar::new("connection-tabs")
            .with_variant(TabVariant::Underline)
            // Each tab stacks the name over the database, so the bar takes the
            // one size whose frame has room for both lines.
            .with_size(Size::Large)
            .selected_index(self.active)
            .on_click(
                cx.listener(|this, index: &usize, window, cx| {
                    this.activate_tab(*index, window, cx)
                }),
            )
            .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                let close_button = workspace.clone();
                let middle_click = workspace.clone();
                let drop = workspace.clone();
                let dragged = DraggedConnectionTab {
                    tab: tab.entity_id(),
                    title: tab.title(cx),
                };

                Tab::new()
                    .aria_label(tab.aria_label(cx))
                    .px_2()
                    // The connection's colour, faint enough that the text on
                    // it keeps its contrast.
                    .when_some(tab.color(cx), |this, color| this.bg(color.tint(cx)))
                    // The engine icon and both lines are drawn by `content`, so
                    // the tab carries no label of its own.
                    .child(tab.content(cx))
                    // Dragged along the bar to reorder, as in a browser; the
                    // keyboard does the same through Move Connection Left /
                    // Right.
                    .on_drag(dragged, |dragged, _offset, _window, cx| {
                        cx.new(|_| dragged.clone())
                    })
                    .drag_over::<DraggedConnectionTab>(|style, _, _, cx| {
                        style.bg(cx.theme().tokens.drop_target)
                    })
                    .on_drop(move |dragged: &DraggedConnectionTab, _window, cx| {
                        drop.update(cx, |this, cx| this.drop_tab(dragged, index, cx))
                            .ok();
                    })
                    // Middle-click closes, the way it does in a browser.
                    .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                        if let Some(workspace) = middle_click.upgrade() {
                            workspace.update(cx, |this, cx| this.close_tab(index, window, cx));
                        }
                    })
                    .suffix(
                        Button::new(SharedString::from(format!("close-connection-{index}")))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label(format!("Close {}", tab.title(cx)))
                            .tooltip_with_action(
                                "Close connection",
                                &CloseConnection,
                                Some("Workspace"),
                            )
                            .on_click(move |_, window, cx| {
                                if let Some(workspace) = close_button.upgrade() {
                                    workspace
                                        .update(cx, |this, cx| this.close_tab(index, window, cx));
                                }
                            }),
                    )
            }))
    }

    /// The session showing in the active tab, if any.
    fn active_session(&self) -> Option<Entity<Session>> {
        match self.tabs.get(self.active)? {
            TabContent::Session(session) => Some(session.clone()),
            TabContent::Connect(_) => None,
        }
    }

    fn on_quick_switcher_click(
        &mut self,
        _: &gpui_kit::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.active_session() {
            crate::ui::quick_switcher::open(session, window, cx);
        }
    }

    fn on_quick_switcher(
        &mut self,
        _: &QuickSwitcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.active_session() {
            crate::ui::quick_switcher::open(session, window, cx);
        }
    }

    fn on_search_schema(&mut self, _: &SearchSchema, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = self.active_session() {
            let _ = crate::ui::schema_search::open(session, window, cx);
        }
    }

    /// The window's own bar: where we are — the connection, then the
    /// database — on the leading edge, and the one search that reaches
    /// every table, tab, and command in the middle. Everything else the bar
    /// used to carry as icons lives in the menu bar and behind the two
    /// breadcrumb menus, where each command is named in words beside its
    /// shortcut. OS buttons are inset by the component.
    ///
    /// On Linux and Windows, where there is no native menu bar, the app's
    /// own menus lead the bar, the way Zed merges them into its title bar,
    /// rather than taking a row of their own under it. macOS keeps the
    /// native bar at the top of the screen.
    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.active_session();
        let in_window_menus = cfg!(not(target_os = "macos"));

        // The bar starts a window move on mouse-move while held, so every
        // interactive child swallows its own press to avoid dragging the
        // window instead. The containers must not: they would swallow the
        // empty space around the controls too, and the bar would stop
        // dragging.
        TitleBar::new()
            // Each menu's button stops its own press, so the space between
            // them still drags the window. The wrapper keeps the bar's
            // full-size root to the width its buttons need.
            .when(in_window_menus, |this| {
                this.child(
                    h_flex()
                        .id("title-bar-menus")
                        .test_support()
                        .flex_none()
                        .h_full()
                        .items_center()
                        .gap_2()
                        .mr_2()
                        .child(div().flex_none().child(self.menu_bar.clone()))
                        // Set off from the breadcrumbs, which the launcher
                        // does not have.
                        .when(session.is_some(), |this| {
                            this.child(div().flex_none().h_4().w_px().bg(cx.theme().border))
                        }),
                )
            })
            .child(h_flex().flex_1().min_w_0().gap_1().when_some(
                session.clone(),
                |this, session| {
                    this.child(
                        h_flex()
                            .min_w_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(self.render_connection_menu(&session, cx)),
                    )
                    // The connection's safety mode, beside its name, for any
                    // mode but the default: from any tab of the session, a
                    // read-only or auto-apply connection says so.
                    .children(crate::ui::safety::safety_badge(
                        "title-safety",
                        session.read(cx).connection().config.safety,
                        cx,
                    ))
                    // A connection the keepalive found dropped says so here,
                    // from any tab, with Reconnect one click away.
                    .children(Session::render_link_badge(&session, cx))
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("/"),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(Session::render_database_picker(&session, cx)),
                    )
                },
            ))
            // The launcher has nothing to search, so the field is only there
            // once a connection is.
            .when(session.is_some(), |this| {
                this.child(
                    Button::new("quick-switcher")
                        .outline()
                        .xsmall()
                        .flex_none()
                        .w(px(280.))
                        .when(in_window_menus, |this| this.mr_2())
                        .icon(IconName::Search)
                        .label("Search tables, tabs, actions…")
                        .accessibility_label("Quick switcher")
                        .tooltip_with_action("Quick switcher", &QuickSwitcher, Some("Session"))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(Self::on_quick_switcher_click)),
                )
            })
            // Centred under macOS's native menu bar; with the menus in the
            // bar, it moves to the trailing edge, beside the window controls.
            .when(!in_window_menus, |this| {
                this.child(div().flex_1().min_w_0())
            })
    }

    /// The connection's name as a menu: the commands about the connection
    /// itself, beside the database picker that switches what it is pointed
    /// at.
    ///
    /// Clicks rather than dispatched actions, for the same reason as the
    /// database picker: the bar sits outside the session's own element, so
    /// a session action would never reach it. Each item still names its
    /// action, so the menu shows the shortcut.
    fn render_connection_menu(
        &self,
        session: &Entity<Session>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (name, color, can_create_database, remote, unuploaded, uploading) = {
            let session = session.read(cx);
            let connection = session.connection();
            let config = &connection.config;
            (
                session.display_name(),
                config.color,
                // A SQLite file is one database; there is no second to make.
                !config.engine.is_file_based(),
                connection.is_remote_file() && !config.safety.is_read_only(),
                session.has_unuploaded_changes(),
                session.is_uploading(),
            )
        };
        let upload_button = session.downgrade();
        let workspace = cx.entity().downgrade();
        let session = session.downgrade();

        let dot = color.map(|color| crate::ui::color_dot(color, cx));
        let button = Button::new("connection")
            .custom(crate::ui::subtle_button(cx))
            .xsmall()
            .max_w(px(200.))
            .label(name.clone())
            .accessibility_label(format!("Connection {name}"))
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _window, _cx| {
                let new_connection = workspace.clone();
                let reconnect = session.clone();
                let disconnect = session.clone();
                let close = workspace.clone();
                let create_database = session.clone();
                let upload = session.clone();
                let menu = menu.item(
                    PopupMenuItem::new("New Connection")
                        .action(Box::new(NewConnection))
                        .on_click(move |_, window, cx| {
                            new_connection
                                .update(cx, |this, cx| this.open_connect_tab(window, cx))
                                .ok();
                        }),
                );
                let menu = if can_create_database {
                    menu.item(
                        PopupMenuItem::new("New Database…").on_click(move |_, window, cx| {
                            create_database
                                .update(cx, |session, cx| {
                                    session.open_create_database_dialog(window, cx)
                                })
                                .ok();
                        }),
                    )
                } else {
                    menu
                };
                let menu = if remote {
                    menu.item(
                        PopupMenuItem::new("Upload to SSH Host")
                            .action(Box::new(UploadFile))
                            .on_click(move |_, window, cx| {
                                upload
                                    .update(cx, |session, cx| {
                                        session.upload_file(false, window, cx)
                                    })
                                    .ok();
                            }),
                    )
                } else {
                    menu
                };
                menu.separator()
                    .item(
                        PopupMenuItem::new("Reconnect")
                            .action(Box::new(Reconnect))
                            .on_click(move |_, window, cx| {
                                reconnect
                                    .update(cx, |session, cx| session.request_reconnect(window, cx))
                                    .ok();
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Disconnect")
                            .action(Box::new(Disconnect))
                            .on_click(move |_, _window, cx| {
                                disconnect
                                    .update(cx, |session, cx| session.disconnect(cx))
                                    .ok();
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Close Connection")
                            .action(Box::new(CloseConnection))
                            .on_click(move |_, window, cx| {
                                close
                                    .update(cx, |this, cx| this.close_tab(this.active, window, cx))
                                    .ok();
                            }),
                    )
            });

        // Said in words as well as offered: a copy that differs from the
        // host's file is the thing most easily forgotten on the way out.
        let upload = (remote && (unuploaded || uploading)).then(|| {
            Button::new("upload-file")
                .xsmall()
                .outline()
                .label(if uploading {
                    "Uploading…"
                } else {
                    "Not uploaded · Upload"
                })
                .loading(uploading)
                .disabled(uploading)
                .tooltip_with_action(
                    "Upload the changed file to its SSH host",
                    &UploadFile,
                    Some("Session"),
                )
                .on_click(move |_, window, cx| {
                    upload_button
                        .update(cx, |session, cx| session.upload_file(false, window, cx))
                        .ok();
                })
        });

        h_flex()
            .min_w_0()
            .gap_1()
            .when_some(dot, |this, dot| this.child(dot))
            .child(button)
            .when_some(upload, |this, upload| this.child(upload))
    }
}

/// Drain the pool in the background; the UI does not wait for it.
fn close(connection: Arc<Connection>) {
    runtime::spawn(async move { connection.close().await });
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A requested value dialog is opened before anything else, so it is
        // on screen in the frame that asked for it; the kit's root hosts it
        // above this tree.
        self.take_value_dialog(window, cx);

        // Every path that moves `active` is caught here, at the latest.
        self.sync_front(cx);

        let body = match &self.tabs[self.active] {
            TabContent::Connect(welcome) => welcome.clone().into_any_element(),
            TabContent::Session(session) => session.clone().into_any_element(),
        };

        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .key_context("Workspace")
            .on_action(cx.listener(Self::on_new_connection))
            .on_action(cx.listener(Self::on_open_sqlite_file))
            .on_action(cx.listener(Self::on_close_connection))
            .on_action(cx.listener(Self::on_quit))
            .on_action(cx.listener(Self::on_show_shortcuts))
            .on_action(cx.listener(Self::on_copy_diagnostics))
            .on_action(cx.listener(Self::on_next_connection))
            .on_action(cx.listener(Self::on_previous_connection))
            .on_action(cx.listener(Self::on_move_connection_left))
            .on_action(cx.listener(Self::on_move_connection_right))
            .on_action(cx.listener(Self::on_quick_switcher))
            .on_action(cx.listener(Self::on_search_schema))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_title_bar(cx))
            // A strip for a single connection is a title the title bar already
            // carries, so it is only worth the row once there is more than one
            // tab to choose between. Closing the last one still works from
            // `Cmd`/`Ctrl`+`Shift`+`W` and the File menu.
            .when(self.tabs.len() > 1, |this| {
                this.child(
                    v_flex()
                        .id("connection-bar")
                        .test_support()
                        .flex_none()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(self.render_tab_bar(cx)),
                )
            })
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
impl Workspace {
    /// Build a workspace from an injected state, so a test never reads the
    /// developer's real workspace file.
    pub(crate) fn with_state_for_test(
        state: WorkspaceState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(state, window, cx)
    }

    /// The state this workspace would write, for a test to check.
    pub(crate) fn state_for_test(&self, cx: &App) -> WorkspaceState {
        self.snapshot(cx)
    }

    pub(crate) fn tab_titles_for_test(&self, cx: &App) -> Vec<String> {
        self.tabs
            .iter()
            .map(|tab| tab.title(cx).to_string())
            .collect()
    }

    /// What each tab announces: its name, tag and database. The tab draws them
    /// itself, so this is the only text a test can read the bar back as.
    pub(crate) fn tab_labels_for_test(&self, cx: &App) -> Vec<String> {
        self.tabs
            .iter()
            .map(|tab| tab.aria_label(cx).to_string())
            .collect()
    }

    /// Open a connection-manager tab, as File › New Connection and the
    /// connection menu do.
    pub(crate) fn open_connect_tab_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_connect_tab(window, cx);
    }

    /// Drop the tab at `from` on the tab at `to`, as a drag along the bar
    /// does.
    pub(crate) fn drop_tab_for_test(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let dragged = DraggedConnectionTab {
            tab: self.tabs[from].entity_id(),
            title: self.tabs[from].title(cx),
        };
        self.drop_tab(&dragged, to, cx);
    }

    pub(crate) fn active_for_test(&self) -> usize {
        self.active
    }

    /// The connection manager in the active tab, to connect from.
    pub(crate) fn value_dialog_for_test(&self) -> Option<Entity<ValueView>> {
        self.value.clone()
    }

    pub(crate) fn active_welcome_for_test(&self) -> Option<Entity<Welcome>> {
        match self.tabs.get(self.active)? {
            TabContent::Connect(welcome) => Some(welcome.clone()),
            TabContent::Session(_) => None,
        }
    }

    pub(crate) fn active_session_for_test(&self) -> Option<Entity<Session>> {
        match self.tabs.get(self.active)? {
            TabContent::Session(session) => Some(session.clone()),
            TabContent::Connect(_) => None,
        }
    }
}
