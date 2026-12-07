//! The welcome screen: a launcher for saved connections.
//!
//! The form that used to sit beside the list is now a dialog
//! ([`ConnectionEditor`]), opened from here. The screen itself is launcher-first:
//! saved connections are cards the user clicks to connect, searchable and
//! ordered most-recently-connected first, with an editor behind "New
//! connection" (and each card's `…` menu).

use std::cmp::Ordering;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::live_region::LiveRegion;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{ActiveTheme, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, EntityId, EventEmitter, ExternalPaths, FocusHandle, Focusable, Global,
    ScrollHandle, Window, actions, div, px,
};
use uuid::Uuid;

use crate::app::{NewConnection, OpenSqliteFile};
use crate::db::store::SecretEdits;
use crate::db::{Connection, ConnectionConfig, Credentials, Engine, runtime, store};
use crate::ui::{notify_error, sql_file};

mod card;
mod editor;
mod password_prompt;

use card::{card_label, render_card};
use editor::{ConnectionEditor, EditorEvent};
pub(crate) use editor::{EditorClose, EditorConnect};
pub(crate) use password_prompt::PromptCancel;
use password_prompt::{PasswordPrompt, PromptAsk, PromptEvent};

actions!(
    zippa_db,
    [
        /// Move the launcher's highlight to the card above.
        SelectPreviousConnection,
        /// Move the launcher's highlight to the card below.
        SelectNextConnection,
        /// Connect to the highlighted card.
        ConnectHighlighted,
        /// Open the editor for the highlighted card.
        EditHighlighted,
        /// Give up on the connection attempt in progress.
        CancelConnect,
    ]
);

/// Width of the password prompt.
const PROMPT_WIDTH: f32 = 420.;

/// A connection attempt in flight.
struct Connecting {
    id: Uuid,
    /// Counts attempts, so one that was cancelled or replaced cannot land
    /// after the attempt that replaced it.
    attempt: u64,
    /// Stops the attempt on the runtime, which drops whatever it had opened
    /// (an SSH tunnel included). `None` under test, where it has already run.
    abort: Option<tokio::task::AbortHandle>,
    /// The editor or prompt it was started from, if any.
    from: Option<EntityId>,
    /// Secrets typed into the prompt with Remember on: written to the
    /// keychain only if this attempt opens the connection, and dropped with
    /// it otherwise.
    remember: Option<SecretEdits>,
}

/// Width of the editor dialog: enough for the form, not a full window.
const EDITOR_WIDTH: f32 = 560.;

pub enum WelcomeEvent {
    /// A connection was opened and the session can start.
    Connected(Arc<Connection>),
}

/// The saved connections, one copy for the whole app.
///
/// Every launcher tab reads and changes this one list rather than a copy of
/// its own: each change writes the whole list, so a launcher holding a list
/// read before another tab added or edited a connection would put the old
/// list back on disk and lose that change.
pub(crate) struct SavedConnections {
    list: Vec<ConnectionConfig>,
    /// Why the file could not be read at startup, for the first launcher.
    load_error: Option<String>,
}

impl Global for SavedConnections {}

impl SavedConnections {
    /// The list, read from disk the first time anything asks.
    pub(crate) fn get(cx: &mut App) -> &[ConnectionConfig] {
        if !cx.has_global::<Self>() {
            let (list, load_error) = match store::load_with_notice() {
                Ok((list, notice)) => (list, notice),
                Err(error) => (Vec::new(), Some(crate::db::health::describe(&error))),
            };
            cx.set_global(Self { list, load_error });
        }
        &cx.global::<Self>().list
    }

    /// The list without loading it: empty before anything has.
    fn read(cx: &App) -> &[ConnectionConfig] {
        cx.try_global::<Self>()
            .map(|saved| saved.list.as_slice())
            .unwrap_or_default()
    }
}

pub struct Welcome {
    /// Search text over the saved list.
    query: Entity<InputState>,
    /// The connection attempt in flight, if any.
    connecting: Option<Connecting>,
    /// Counts connection attempts; see [`Connecting::attempt`].
    attempts: u64,
    /// The card the keyboard is on, as an index into the cards shown. Enter
    /// connects to it; the arrows move it while the caret stays in the
    /// search box.
    highlight: usize,
    /// The card list's scroll position, so a highlight moved off screen by
    /// the arrows is scrolled into view.
    list_scroll: ScrollHandle,
    /// Counts card activations, so a keychain lookup for a card the user
    /// has since moved on from does not prompt or connect.
    activations: u64,
    /// The password prompt open over the launcher, if any.
    prompt: Option<Entity<PasswordPrompt>>,
    /// Why the keychain could not be read the last time it was asked, so a
    /// prompt opened for a refused password does not offer to keep it.
    keychain_unavailable: Option<String>,
    /// An error to show in the banner at the top of the screen.
    error: Option<String>,
    /// Whether the saved list failed to load, so an empty screen may not
    /// mean there are none. Kept apart from `error`, which a failed connect
    /// also sets.
    load_failed: bool,
    /// The editor dialog open over the screen, if any.
    editor: Option<Entity<ConnectionEditor>>,
    /// Held by the launcher itself, so its own key context answers even when
    /// the screen has no search box to focus.
    focus: FocusHandle,
}

impl EventEmitter<WelcomeEvent> for Welcome {}

impl Welcome {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        SavedConnections::get(cx);
        // Shown once, by the first launcher: the file has been moved aside, so
        // the next one has nothing more to say about it.
        let error = cx.global_mut::<SavedConnections>().load_error.take();
        // Another tab's change to the list is this one's to show.
        cx.observe_global::<SavedConnections>(|_, cx| cx.notify())
            .detach();

        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search connections"));
        cx.subscribe_in(&query, window, Self::on_search_event)
            .detach();

        Self {
            query,
            connecting: None,
            attempts: 0,
            highlight: 0,
            list_scroll: ScrollHandle::default(),
            activations: 0,
            prompt: None,
            keychain_unavailable: None,
            load_failed: error.is_some(),
            error,
            editor: None,
            focus: cx.focus_handle(),
        }
    }

    fn on_search_event(
        &mut self,
        _query: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A new search puts the highlight back on the best match. Enter is
        // bound to `ConnectHighlighted` under the box itself, so the box
        // never sees it.
        if matches!(event, InputEvent::Change) {
            self.highlight = 0;
            cx.notify();
        }
    }

    /// The cards the search leaves, in the order they are drawn.
    fn visible(&self, cx: &App) -> Vec<ConnectionConfig> {
        let query = self.query.read(cx).value().trim().to_string();
        ordered(SavedConnections::read(cx))
            .into_iter()
            .filter(|config| matches_query(config, &query))
            .cloned()
            .collect()
    }

    /// The highlighted card, if any is shown.
    fn highlighted(&self, cx: &App) -> Option<ConnectionConfig> {
        let visible = self.visible(cx);
        let index = self.highlight.min(visible.len().saturating_sub(1));
        visible.into_iter().nth(index)
    }

    fn move_highlight(&mut self, step: isize, cx: &mut Context<Self>) {
        let count = self.visible(cx).len();
        if count == 0 {
            return;
        }
        let current = self.highlight.min(count - 1);
        self.highlight = current.saturating_add_signed(step).min(count - 1);
        self.list_scroll.scroll_to_item(self.highlight);
        cx.notify();
    }

    fn on_select_previous(
        &mut self,
        _: &SelectPreviousConnection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_highlight(-1, cx);
    }

    fn on_select_next(
        &mut self,
        _: &SelectNextConnection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_highlight(1, cx);
    }

    /// Enter in the search box: connect to the highlighted card, the way a
    /// click on it does (so a production auto-apply card still asks). With
    /// no card shown, nothing happens.
    fn on_connect_highlighted(
        &mut self,
        _: &ConnectHighlighted,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(config) = self.highlighted(cx) {
            self.connect_saved_with_confirmation(config, window, cx);
        }
    }

    /// Cmd+Enter in the search box: edit the highlighted card.
    fn on_edit_highlighted(
        &mut self,
        _: &EditHighlighted,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(config) = self.highlighted(cx) {
            self.edit(config.id, window, cx);
        }
    }

    fn on_cancel_connect(
        &mut self,
        _: &CancelConnect,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.connecting.is_some() {
            self.cancel_connect(cx);
        } else {
            cx.propagate();
        }
    }

    /// Stop the attempt in flight, closing whatever it opened, and put its
    /// card back as it was: a cancel is not a failure, so no banner. An
    /// editor or prompt that started it is told.
    fn cancel_connect(&mut self, cx: &mut Context<Self>) {
        let Some(connecting) = self.connecting.take() else {
            return;
        };
        if let Some(abort) = connecting.abort {
            abort.abort();
        }
        if let Some(editor) = self.origin_editor(connecting.from) {
            editor.update(cx, |editor, cx| {
                editor.connect_failed("the connection was cancelled".into(), cx)
            });
        }
        if let Some(prompt) = self.origin_prompt(connecting.from) {
            prompt.update(cx, |prompt, cx| {
                prompt.connect_failed("the connection was cancelled".into(), cx)
            });
        }
        cx.notify();
    }

    /// Put the caret in the search box when there is something to search, or
    /// on the launcher itself so its shortcuts keep working on an empty screen.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !SavedConnections::read(cx).is_empty() {
            self.query.update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.focus.focus(window, cx);
        }
    }

    fn is_connecting(&self, id: &Uuid) -> bool {
        self.connecting
            .as_ref()
            .is_some_and(|connecting| connecting.id == *id)
    }

    /// Open the editor for a new connection, or pre-filled from `config`.
    fn open_editor(
        &mut self,
        config: Option<ConnectionConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // One editor at a time: a second New while one is open must not stack
        // another, or the first dialog's close would clear `editor` from under
        // the second.
        if self.editor.is_some() {
            return;
        }

        let title = if config.is_some() {
            "Edit connection"
        } else {
            "New connection"
        };

        let editor = cx.new(|cx| ConnectionEditor::new(config, window, cx));
        cx.subscribe_in(&editor, window, Self::on_editor_event)
            .detach();
        self.editor = Some(editor.clone());

        let welcome = cx.entity().downgrade();
        let body = editor.clone();
        let closer = editor.downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let welcome = welcome.clone();
            let closer = closer.clone();
            // The dialog's own ✕ and a click on the backdrop would close it
            // with no say from the form, losing whatever was typed; this ✕
            // goes through the form's own close, which asks first.
            dialog
                .w(px(EDITOR_WIDTH))
                .h(px(600.))
                .title(
                    h_flex().w_full().justify_between().child(title).child(
                        Button::new("editor-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label("Close")
                            .tooltip_with_action("Close", &EditorClose, Some("ConnectionEditor"))
                            .on_click(move |_, _window, cx| {
                                closer
                                    .update(cx, |editor, cx| editor.request_close(cx))
                                    .ok();
                            }),
                    ),
                )
                .close_button(false)
                .overlay_closable(false)
                .keyboard(false)
                .on_close(move |_, _window, cx| {
                    welcome
                        .update(cx, |this, cx| {
                            this.editor = None;
                            cx.notify();
                        })
                        .ok();
                })
                .child(body.clone())
        });

        editor.update(cx, |editor, cx| editor.focus(window, cx));
    }

    /// Take the editor away and hand focus back to the launcher.
    fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        window.close_dialog(cx);
        cx.notify();
    }

    fn on_editor_event(
        &mut self,
        editor: &Entity<ConnectionEditor>,
        event: &EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            EditorEvent::Saved { config, secrets } => {
                self.save(config.clone(), secrets.clone(), None, window, cx);
                self.close_editor(window, cx);
            }
            EditorEvent::Connect {
                config,
                secrets,
                save,
            } => {
                // Whether the keychain can hold a secret for it is decided
                // before this save, which would make a new connection look
                // saved without having stored one.
                let saved = SavedConnections::read(cx)
                    .iter()
                    .any(|saved| saved.id == config.id);
                if *save {
                    // The form edits the saved connection from here on, so a
                    // second Connect updates it rather than adding another;
                    // it reads as saved only once the write has landed, and
                    // only as far as what was submitted.
                    let submitted = editor.read(cx).snapshot(cx);
                    editor.update(cx, |editor, cx| editor.adopt_id(config.id, cx));
                    let weak = editor.downgrade();
                    let on_saved: OnSaved = Box::new(move |cx| {
                        weak.update(cx, |editor, cx| editor.mark_saved(submitted, cx))
                            .ok();
                    });
                    self.save(config.clone(), secrets.clone(), Some(on_saved), window, cx);
                }
                // The editor stays open until the connection does: a failure
                // is reported in it, with the form as it was typed. An
                // untouched box reports no secret; a saved connection then
                // connects with whatever the keychain holds, the way a card
                // click does (`store::credentials` decides). A box the user
                // emptied is no secret at all.
                self.connect_resolving(
                    config.clone(),
                    secrets.clone(),
                    saved,
                    Some(editor.entity_id()),
                    cx,
                );
            }
            EditorEvent::Dismissed => self.close_editor(window, cx),
        }
    }

    fn on_new_connection(
        &mut self,
        _: &NewConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_editor(None, window, cx);
    }

    /// Save the editor's config into the list and the store.
    ///
    /// Each of `secrets` is `None` when the user never touched its box, which
    /// leaves whatever the keychain already holds alone; an empty string means
    /// they emptied the box on purpose, which forgets it.
    ///
    /// `on_saved` runs once the list and the secrets are both stored.
    fn save(
        &mut self,
        config: ConnectionConfig,
        secrets: SecretEdits,
        on_saved: Option<OnSaved>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (connections, ticket) = change_saved(cx, |list| {
            match list.iter_mut().find(|saved| saved.id == config.id) {
                Some(saved) => {
                    // Editing a connection is not connecting to it, so its
                    // "last connected" stamp survives the edit: the card keeps
                    // its place in most-recent-first order and its "Connected
                    // … ago" line.
                    let last_connected = saved.last_connected;
                    *saved = config.clone();
                    saved.last_connected = last_connected;
                }
                None => list.push(config.clone()),
            }
        });

        // The list is small, but writing it is still disk I/O; the keychain is a
        // second, slower one behind it.
        let id = config.id;
        store_in_background_then(
            move || {
                store::save(&connections, ticket)?;
                secrets.save(&id)
            },
            on_saved,
            cx,
        );
    }

    /// Connect to a saved connection the way a card click does, asking first
    /// when it is the footgun the colour exists to flag: production, set to
    /// auto-apply. The editor already warns about this combination while it
    /// is being set up, but that warning is easy to click past and easy to
    /// forget by the time the card is clicked days later — this is the last
    /// chance to catch it before a write goes out unasked. Every other
    /// connection connects straight away, as it always has.
    pub(crate) fn connect_saved_with_confirmation(
        &mut self,
        config: ConnectionConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // One question at a time; the confirm funnels into `connect`, which
        // carries the in-flight guard.
        if window.has_active_dialog(cx) {
            return;
        }

        if !config.is_risky_auto_apply() {
            self.connect_saved(config, window, cx);
            return;
        }

        let name = config.display_name();
        let welcome = cx.entity().downgrade();

        window.open_alert_dialog(cx, move |alert, _window, _cx| {
            let welcome = welcome.clone();
            let config = config.clone();
            alert
                .title(format!("Connect to {name}?"))
                .description(
                    "This connection is marked production and set to auto-apply: edits are \
                     written the moment you leave a row, with no confirmation.",
                )
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Connect")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("Cancel")
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    if let Some(welcome) = welcome.upgrade() {
                        welcome.update(cx, |this, cx| {
                            this.connect_saved(config.clone(), window, cx)
                        });
                    }
                    true
                })
        });
    }

    /// Connect to a saved connection, looking its secrets up on demand.
    ///
    /// A secret the keychain cannot supply is asked for in the password
    /// prompt instead (see [`store::saved_secrets`]).
    fn connect_saved(
        &mut self,
        config: ConnectionConfig,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Activating another card gives up the attempt in flight now, before
        // the lookup, so its prompt (if it needs one) never sits beside a
        // connection still opening for the card before it.
        if self
            .connecting
            .as_ref()
            .is_some_and(|connecting| connecting.id != config.id)
        {
            self.cancel_connect(cx);
        }
        self.activations += 1;
        let activation = self.activations;
        let lookup = {
            let config = config.clone();
            cx.background_spawn(async move { store::saved_secrets(&config) })
        };
        cx.spawn(async move |this, cx| {
            let found = lookup.await;
            this.update_in(cx, |this, window, cx| {
                // Another card was activated while this one was looked up.
                if this.activations != activation {
                    return;
                }
                this.keychain_unavailable = found.unavailable.clone();
                if found.must_ask() {
                    let ask = PromptAsk {
                        password: false,
                        ssh: found.ask_ssh,
                        keychain_unavailable: found.unavailable,
                        error: None,
                    };
                    this.open_prompt(config, found.credentials, ask, window, cx);
                } else {
                    this.connect(config, found.credentials, None, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Ask for the secrets `ask` names before connecting to `config`;
    /// `known` holds whatever the keychain did supply.
    fn open_prompt(
        &mut self,
        config: ConnectionConfig,
        known: Credentials,
        ask: PromptAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // One dialog at a time.
        if self.prompt.is_some() || window.has_active_dialog(cx) {
            return;
        }
        let title = format!("Password for {}", config.display_name());
        let prompt = cx.new(|cx| PasswordPrompt::new(config.clone(), known, ask, window, cx));
        cx.subscribe_in(&prompt, window, move |this, prompt, event, window, cx| {
            this.on_prompt_event(prompt, &config, event, window, cx)
        })
        .detach();
        self.prompt = Some(prompt.clone());

        let welcome = cx.entity().downgrade();
        let body = prompt.clone();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let welcome = welcome.clone();
            dialog
                .w(px(PROMPT_WIDTH))
                .title(title.clone())
                .on_close(move |_, _window, cx| {
                    welcome.update(cx, |this, cx| this.prompt_closed(cx)).ok();
                })
                .child(body.clone())
        });
        prompt.update(cx, |prompt, cx| prompt.focus(window, cx));
        cx.notify();
    }

    /// The prompt went away, however it went: an attempt it started goes
    /// with it.
    fn prompt_closed(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        if self
            .connecting
            .as_ref()
            .is_some_and(|connecting| connecting.from == Some(prompt.entity_id()))
        {
            self.cancel_connect(cx);
        }
        cx.notify();
    }

    fn close_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.is_some() {
            self.prompt_closed(cx);
            window.close_dialog(cx);
        }
    }

    fn on_prompt_event(
        &mut self,
        prompt: &Entity<PasswordPrompt>,
        config: &ConnectionConfig,
        event: &PromptEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PromptEvent::Connect {
                credentials,
                typed,
                remember,
            } => {
                self.connect(
                    config.clone(),
                    credentials.clone(),
                    Some(prompt.entity_id()),
                    window,
                    cx,
                );
                if let Some(connecting) = self.connecting.as_mut()
                    && connecting.from == Some(prompt.entity_id())
                {
                    connecting.remember = remember.then(|| typed.clone());
                }
            }
            PromptEvent::Cancelled => self.close_prompt(window, cx),
        }
    }

    /// The open prompt, when it is the one `from` names.
    fn origin_prompt(&self, from: Option<EntityId>) -> Option<Entity<PasswordPrompt>> {
        let from = from?;
        self.prompt
            .clone()
            .filter(|prompt| prompt.entity_id() == from)
    }

    /// Work out the secrets to connect with off the UI thread, then connect.
    ///
    /// The credential store can prompt, or simply be slow, so it is not read on
    /// the UI thread; the connect starts when the secrets come back. Only the
    /// secrets the connection can use are asked for (`store::credentials`), so
    /// a file database never touches the keychain at all.
    ///
    /// `from` is the editor the connect was started from, if any: only that
    /// editor hears how it went.
    fn connect_resolving(
        &mut self,
        config: ConnectionConfig,
        secrets: SecretEdits,
        saved: bool,
        from: Option<EntityId>,
        cx: &mut Context<Self>,
    ) {
        let credentials = {
            let config = config.clone();
            cx.background_spawn(async move { store::credentials(&config, &secrets, saved) })
        };
        cx.spawn(async move |this, cx| {
            let credentials = credentials.await;
            this.update_in(cx, |this, window, cx| match credentials {
                Ok(credentials) => this.connect(config, credentials, from, window, cx),
                Err(error) => {
                    this.connect_failed(crate::db::health::describe(&error), from, window, cx)
                }
            })
            .ok();
        })
        .detach();
    }

    /// Open a saved connection by id, connecting to it right away.
    ///
    /// This is the path a card click takes, so a restored connection starts up
    /// exactly the way a manual one does: its password comes from the keychain
    /// and the failure is shown on the launcher.
    pub(crate) fn open(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = SavedConnections::read(cx)
            .iter()
            .find(|config| config.id == id)
            .cloned()
        else {
            return;
        };
        self.connect_saved(config, window, cx);
    }

    /// Open `config` with `credentials`, and hand the live connection on.
    fn connect(
        &mut self,
        config: ConnectionConfig,
        credentials: Credentials,
        from: Option<EntityId>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // One connection attempt at a time: a second activation while the
        // first is still opening must not start another, or two live sessions
        // would open on the one connection. An editor that asked is told, or
        // its Connect would spin on with nothing behind it. A card or the
        // prompt asking for another connection gives up the first attempt
        // and starts the new one, so a click is never silently dropped.
        if let Some(current) = &self.connecting {
            if self.origin_editor(from).is_some() {
                if let Some(editor) = self.origin_editor(from) {
                    editor.update(cx, |editor, cx| {
                        editor.connect_failed(
                            "another connection is still opening; try again once it has".into(),
                            cx,
                        )
                    });
                }
                return;
            }
            if current.id == config.id && current.from == from {
                return;
            }
            self.cancel_connect(cx);
        }

        self.attempts += 1;
        let attempt = self.attempts;
        self.error = None;

        let id = config.id;
        // Kept for a prompt after a refusal: the secret that was not
        // refused is still good.
        let used = credentials.clone();
        let task = runtime::spawn({
            let config = config.clone();
            async move { Connection::open_with(config, credentials).await }
        });
        self.connecting = Some(Connecting {
            id,
            attempt,
            abort: task.abort_handle(),
            from,
            remember: None,
        });
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                // Cancelled, or replaced by a later attempt: that one owns
                // the card now, and this one has nothing left to say.
                if this
                    .connecting
                    .as_ref()
                    .is_none_or(|connecting| connecting.attempt != attempt)
                {
                    return;
                }
                let remember = this
                    .connecting
                    .take()
                    .and_then(|connecting| connecting.remember);
                match result {
                    Ok(Ok(connection)) => {
                        this.error = None;
                        // Only the editor that asked: one opened over the
                        // launcher since a card click has nothing to do with it.
                        if this.origin_editor(from).is_some() {
                            this.close_editor(window, cx);
                        }
                        if this.origin_prompt(from).is_some() {
                            this.close_prompt(window, cx);
                        }
                        // What was typed into the prompt is kept only now
                        // that it got the connection in.
                        if let Some(secrets) = remember {
                            let id = connection.config.id;
                            store_in_background(move || secrets.save(&id), cx);
                        }
                        this.mark_connected(&connection.config.id, cx);
                        cx.emit(WelcomeEvent::Connected(Arc::new(connection)));
                    }
                    Ok(Err(error)) => {
                        let message = crate::db::health::describe(&error);
                        // A refused password on a card click is asked for
                        // again, with the server's answer in the prompt.
                        let refused = crate::db::health::refused_secret(&error);
                        let prompt = this.origin_prompt(from);
                        if let (Some(refused), Some(prompt)) = (refused, &prompt) {
                            // The prompt that asked hears it, and gains the
                            // refused secret's box if it lacked one; the
                            // secret that got through is kept.
                            prompt.update(cx, |prompt, cx| {
                                prompt.refused(refused, used, message, window, cx)
                            });
                        } else if let Some(refused) = refused
                            && from.is_none()
                        {
                            let ask = PromptAsk {
                                password: refused == crate::db::health::Refused::Password,
                                ssh: refused == crate::db::health::Refused::Ssh,
                                keychain_unavailable: this.keychain_unavailable.clone(),
                                error: Some(message),
                            };
                            this.open_prompt(config, used, ask, window, cx);
                        } else {
                            this.connect_failed(message, from, window, cx);
                        }
                    }
                    Err(_) => {
                        this.connect_failed(
                            "the connection was cancelled".into(),
                            from,
                            window,
                            cx,
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Say why a connect failed: in the editor when it was started from
    /// there, so the form is still in front of the user to fix, otherwise in
    /// the launcher's banner.
    fn connect_failed(
        &mut self,
        message: String,
        from: Option<EntityId>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.origin_editor(from) {
            editor.update(cx, |editor, cx| editor.connect_failed(message, cx));
            return;
        }
        if let Some(prompt) = self.origin_prompt(from) {
            prompt.update(cx, |prompt, cx| prompt.connect_failed(message, cx));
            return;
        }
        // The banner is the launcher's place for it; a toast as well would
        // only say it twice.
        self.error = Some(message);
        cx.notify();
    }

    /// The open editor, when it is the one `from` names.
    fn origin_editor(&self, from: Option<EntityId>) -> Option<Entity<ConnectionEditor>> {
        let from = from?;
        self.editor
            .clone()
            .filter(|editor| editor.entity_id() == from)
    }

    /// Record that a connection was just opened, for most-recent-first order.
    fn mark_connected(&mut self, id: &Uuid, cx: &mut Context<Self>) {
        let (connections, ticket) = change_saved(cx, |list| {
            if let Some(config) = list.iter_mut().find(|config| &config.id == id) {
                config.last_connected = Some(jiff::Timestamp::now());
            }
        });

        // Writes the launcher's own in-memory list, the same path every other
        // mutation goes through (`save`, `delete_confirmed`), rather than a
        // separate load-mutate-save against the file: a second read of the
        // file here could race a concurrent save from the editor — e.g. a
        // newly added connection whose own write has not landed yet — and
        // overwrite it with a copy that never had the edit. `store_in_background`
        // also surfaces a failed write as a toast rather than only `eprintln!`.
        // The list is the app's one copy, so a launcher in another tab writing
        // it later cannot undo this (see `SavedConnections`).
        store_in_background(move || store::save(&connections, ticket), cx);
    }

    /// Open the editor pre-filled from the saved connection.
    fn edit(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = SavedConnections::read(cx)
            .iter()
            .find(|config| config.id == id)
            .cloned()
        else {
            return;
        };
        self.open_editor(Some(config), window, cx);
    }

    /// Copy a saved connection under a new id, without its stored password.
    fn duplicate(&mut self, id: Uuid, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = SavedConnections::read(cx)
            .iter()
            .find(|config| config.id == id)
            .cloned()
        else {
            return;
        };

        let mut copy = source.clone();
        copy.id = Uuid::new_v4();
        copy.last_connected = None;
        if !source.name.trim().is_empty() {
            copy.name = format!("{} copy", source.name.trim());
        }
        let (connections, ticket) = change_saved(cx, |list| list.push(copy));
        store_in_background(move || store::save(&connections, ticket), cx);
    }

    /// Ask before throwing a saved connection away.
    fn delete(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = SavedConnections::read(cx)
            .iter()
            .find(|config| config.id == id)
            .cloned()
        else {
            return;
        };
        let name = config.display_name();
        let welcome = cx.entity().downgrade();

        window.open_alert_dialog(cx, move |alert, _window, _cx| {
            let welcome = welcome.clone();
            alert
                .title(format!("Delete \"{name}\"?"))
                .description(
                    "This removes the saved connection, its stored password, its query \
                     history, and its saved Agents threads.",
                )
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Delete")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("Cancel")
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    if let Some(welcome) = welcome.upgrade() {
                        welcome.update(cx, |this, cx| this.delete_confirmed(id, window, cx));
                    }
                    true
                })
        });
    }

    fn delete_confirmed(&mut self, id: Uuid, _window: &mut Window, cx: &mut Context<Self>) {
        let (connections, ticket) = change_saved(cx, |list| list.retain(|config| config.id != id));
        // Saved Agents threads go with their connection: they may hold
        // pasted secrets, and nothing could list them any more.
        let threads = crate::db::agent::threads::threads_dir(id).ok();
        store_in_background(
            move || {
                store::save(&connections, ticket)?;
                // Its query history goes too, for the same reasons — once the
                // list without it is saved, so a failed save keeps both. The
                // removal is handed to the history's own writer.
                crate::db::history::clear(Some(id));
                store::delete_password(&id)?;
                store::delete_ssh_secret(&id)?;
                match threads {
                    Some(dir) => crate::db::agent::threads::delete_dir(&dir),
                    None => Ok(()),
                }
            },
            cx,
        );
    }

    /// Open the platform file picker and start a SQLite connection from it.
    pub(crate) fn open_sqlite_file(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let prompt = sql_file::prompt_for_open(cx);
        cx.spawn(async move |this, cx| {
            let paths = match prompt.await {
                Ok(Some(paths)) => paths,
                Ok(None) => return,
                // No picker to show (a Linux desktop with no portal, say):
                // said, rather than the command doing nothing.
                Err(error) => {
                    let message = format!(
                        "could not show a file picker: {}",
                        crate::db::health::describe(&error)
                    );
                    this.update_in(cx, |this, window, cx| this.show_error(message, window, cx))
                        .ok();
                    return;
                }
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };

            this.update_in(cx, |this, window, cx| {
                this.open_sqlite_path(path, window, cx)
            })
            .ok();
        })
        .detach();
    }

    /// The connection editor for the SQLite file at `path`, named after the
    /// file, so a connection is one click away (and saving it is the
    /// editor's to offer, as for any other).
    pub(crate) fn open_sqlite_path(
        &mut self,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // One editor at a time; the file chosen must not just vanish.
        if self.editor.is_some() {
            notify_error(
                window,
                cx,
                format!(
                    "Error: {} was not opened: close the connection editor first",
                    path.display()
                ),
            );
            return;
        }
        match sqlite_config(&path) {
            Ok(config) => self.open_editor(Some(config), window, cx),
            Err(message) => self.show_error(message, window, cx),
        }
    }

    /// Show `message` in the launcher's banner.
    fn show_error(&mut self, message: String, _window: &mut Window, cx: &mut Context<Self>) {
        self.error = Some(message);
        cx.notify();
    }

    /// A SQLite file dropped on the launcher: the first one that looks like
    /// a database opens in the editor.
    fn on_drop_paths(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = paths
            .paths()
            .iter()
            .find(|path| path.is_file() && is_sqlite_path(path))
        {
            self.open_sqlite_path(path.clone(), window, cx);
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .max_w(px(640.))
            .mx_auto()
            .flex_none()
            .justify_between()
            .gap_3()
            .px_6()
            .pt_6()
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xl().child("Zippa DB"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("Pick a connection, or set up a new one."),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("welcome-open-sqlite-file")
                            .outline()
                            .label("Open SQLite file…")
                            .tooltip_with_action(
                                "Open SQLite file",
                                &OpenSqliteFile,
                                Some("Welcome"),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.open_sqlite_file(window, cx)
                                }),
                            ),
                    )
                    .child(
                        Button::new("welcome-new-connection")
                            .primary()
                            .label("New connection")
                            .tooltip_with_action("New connection", &NewConnection, Some("Welcome"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_editor(None, window, cx)
                            })),
                    ),
            )
    }

    fn render_error(&self, error: &str, cx: &mut Context<Self>) -> impl IntoElement {
        // In the same column as the search box and the cards, so it reads as
        // part of the list it is about.
        div()
            .id("error-banner")
            .flex_none()
            .w_full()
            .max_w(px(640.))
            .mx_auto()
            .px_6()
            .pt_3()
            .child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .max_h(px(96.))
                            .overflow_y_scrollbar()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(format!("Error: {error}")),
                    )
                    .child(
                        crate::ui::copy_error_button("copy-welcome-error", error.to_string())
                            .flex_none(),
                    ),
            )
    }

    /// The search box and the cards it filters, or the empty state.
    fn render_body(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        if SavedConnections::read(cx).is_empty() {
            return self.render_empty(cx).into_any_element();
        }

        let visible = self.visible(cx);
        let highlight = self.highlight.min(visible.len().saturating_sub(1));
        // Said aloud as the highlight moves, while the caret is in the search
        // box: the card itself never takes the focus, so nothing else would
        // tell a screen reader which one Enter is about to open.
        let announce = self
            .query
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            .then(|| visible.get(highlight).map(card_label))
            .flatten();

        // A single reading column, centered and capped so the cards stay a
        // comfortable width on a wide window.
        v_flex()
            .w_full()
            .max_w(px(640.))
            .mx_auto()
            .flex_1()
            .min_h_0()
            .px_6()
            .pt_3()
            .pb_6()
            .gap_3()
            .child(Input::new(&self.query).id("connection-search"))
            .when(visible.is_empty(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("No connections match"),
                )
            })
            .child(
                div()
                    .id("connections")
                    .flex_1()
                    .min_h_0()
                    // The cards are the container's own children, so the
                    // highlight's index is the item to scroll to.
                    .flex()
                    .flex_col()
                    .gap_2()
                    .track_scroll(&self.list_scroll)
                    .overflow_y_scrollbar()
                    .children(
                        visible.iter().enumerate().map(|(index, config)| {
                            render_card(self, config, index == highlight, cx)
                        }),
                    ),
            )
            .when_some(announce, |this, label| {
                this.child(
                    LiveRegion::new("connection-highlight", label)
                        .absolute()
                        .size_0()
                        .overflow_hidden(),
                )
            })
            .into_any_element()
    }

    /// The state shown before any connection is saved.
    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .p_6()
            // Beside a load error, "yet" would say there never were any.
            .child(div().text_lg().child(if self.load_failed {
                "No connections to show"
            } else {
                "No connections yet"
            }))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Add a connection to start querying your databases."),
            )
            .child(
                Button::new("empty-new-connection")
                    .primary()
                    .label("New connection")
                    .tooltip_with_action("New connection", &NewConnection, Some("Welcome"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_editor(None, window, cx)),
                    ),
            )
            .child(
                Button::new("open-sqlite-file")
                    .outline()
                    .label("Open SQLite file…")
                    .tooltip_with_action("Open SQLite file", &OpenSqliteFile, Some("Welcome"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_sqlite_file(window, cx))),
            )
    }

    /// The card the launcher's highlight is on.
    #[cfg(test)]
    pub(crate) fn highlighted_for_test(&self, cx: &App) -> Option<Uuid> {
        self.highlighted(cx).map(|config| config.id)
    }

    /// The connection an attempt is in flight for.
    #[cfg(test)]
    pub(crate) fn connecting_for_test(&self) -> Option<Uuid> {
        self.connecting.as_ref().map(|connecting| connecting.id)
    }

    /// Pretend an attempt for `id` is still opening, the way one to an
    /// unreachable host would be (under test, a real one has already ended).
    #[cfg(test)]
    pub(crate) fn start_connecting_for_test(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.attempts += 1;
        self.connecting = Some(Connecting {
            id,
            attempt: self.attempts,
            abort: None,
            from: None,
            remember: None,
        });
        cx.notify();
    }

    /// The password prompt open over the launcher.
    #[cfg(test)]
    pub(crate) fn prompt_for_test(&self) -> Option<Entity<PasswordPrompt>> {
        self.prompt.clone()
    }

    /// Put the saved list in place without touching the on-disk store.
    #[cfg(test)]
    pub(crate) fn set_connections_for_test(
        &mut self,
        connections: Vec<ConnectionConfig>,
        cx: &mut Context<Self>,
    ) {
        change_saved(cx, |list| *list = connections);
    }

    /// Show an error banner without a live connection attempt.
    #[cfg(test)]
    pub(crate) fn show_error_for_test(
        &mut self,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.error = Some(message.into());
        cx.notify();
    }

    /// The banner's message, if one is showing.
    #[cfg(test)]
    pub(crate) fn error_for_test(&self) -> Option<String> {
        self.error.clone()
    }

    /// Whether the editor dialog is open over the launcher.
    #[cfg(test)]
    pub(crate) fn editor_open_for_test(&self) -> bool {
        self.editor.is_some()
    }

    /// What the open editor would connect with.
    #[cfg(test)]
    pub(crate) fn editor_config_for_test(&self, cx: &App) -> Option<ConnectionConfig> {
        self.editor
            .as_ref()
            .map(|editor| editor.read(cx).config_for_test(cx))
    }

    /// The saved connections as the launcher holds them.
    #[cfg(test)]
    pub(crate) fn connections_for_test<'a>(&self, cx: &'a App) -> &'a [ConnectionConfig] {
        SavedConnections::read(cx)
    }

    /// Save a connection the way the editor's Save button does. `password` is
    /// `None` for a box the user never touched.
    #[cfg(test)]
    pub(crate) fn save_for_test(
        &mut self,
        config: ConnectionConfig,
        password: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let secrets = SecretEdits {
            password: password.map(str::to_string),
            ssh: None,
        };
        self.save(config, secrets, None, window, cx);
    }

    /// Open the editor pre-filled from a saved connection, as its card does.
    #[cfg(test)]
    pub(crate) fn edit_for_test(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(id, window, cx);
    }

    /// The password the open editor would write to the keychain, for a test to
    /// read. `None` when the box has not been typed in.
    #[cfg(test)]
    pub(crate) fn editor_password_intent_for_test(&self, cx: &App) -> Option<String> {
        self.editor
            .as_ref()
            .and_then(|editor| editor.read(cx).password_intent_for_test(cx))
    }

    /// Put the caret in the open editor's password box, the way a click would.
    #[cfg(test)]
    pub(crate) fn focus_editor_password_for_test(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        editor.update(cx, |editor, cx| editor.focus_password_for_test(window, cx));
    }

    /// Open the editor on a new connection, as "New connection" does.
    #[cfg(test)]
    pub(crate) fn new_connection_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_editor(None, window, cx);
    }

    /// Run `f` against the open editor.
    #[cfg(test)]
    pub(crate) fn with_editor_for_test<R>(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut ConnectionEditor, &mut Context<ConnectionEditor>) -> R,
    ) -> R {
        let editor = self.editor.clone().expect("the editor should be open");
        editor.update(cx, f)
    }

    /// Duplicate a connection the way the card's `…` menu does.
    #[cfg(test)]
    pub(crate) fn duplicate_for_test(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.duplicate(id, window, cx);
    }

    /// Remove a connection outright, as the confirmation dialog's Delete does.
    #[cfg(test)]
    pub(crate) fn delete_confirmed_for_test(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_confirmed(id, window, cx);
    }
}

/// Run a store write on the background executor, reporting a failure on the
/// launcher the way a synchronous write used to.
///
/// The connection list is small, but writing it is still disk I/O and the UI
/// thread should not wait on it; the keychain behind it is slower still.
/// Change the app's one list of saved connections and return what to write,
/// with the ticket that orders the write after every change made before it.
/// Every launcher observes the list, so each one redraws.
fn change_saved(
    cx: &mut App,
    change: impl FnOnce(&mut Vec<ConnectionConfig>),
) -> (Vec<ConnectionConfig>, store::Ticket) {
    SavedConnections::get(cx);
    let saved = cx.global_mut::<SavedConnections>();
    change(&mut saved.list);
    (saved.list.clone(), store::ticket())
}

/// Record a connection's agent settings in the saved list and on disk.
///
/// The Agents panel changes them in place; this is what makes the choice
/// survive a restart and follow the connection. A connection that was never
/// saved (connected without saving) has no entry, and keeps the choice for the
/// session only.
pub(crate) fn remember_agent_settings(
    id: Uuid,
    access: crate::db::AgentAccess,
    approval: crate::db::WriteApproval,
    cx: &mut App,
) {
    let mut found = false;
    let (connections, ticket) = change_saved(cx, |list| {
        if let Some(config) = list.iter_mut().find(|config| config.id == id) {
            config.agent_access = access;
            config.agent_approval = approval;
            found = true;
        }
    });
    if !found {
        return;
    }
    cx.background_spawn(async move {
        if let Err(error) = store::save(&connections, ticket) {
            eprintln!("could not save the agent settings: {error:#}");
        }
    })
    .detach();
}

/// What to do once a save has landed on disk.
type OnSaved = Box<dyn FnOnce(&mut App)>;

fn store_in_background<F>(work: F, cx: &mut Context<Welcome>)
where
    F: FnOnce() -> anyhow::Result<()> + Send + 'static,
{
    store_in_background_then(work, None, cx);
}

/// [`store_in_background`], running `on_ok` if the work succeeded.
fn store_in_background_then<F>(work: F, on_ok: Option<OnSaved>, cx: &mut Context<Welcome>)
where
    F: FnOnce() -> anyhow::Result<()> + Send + 'static,
{
    let result = cx.background_spawn(async move { work() });
    cx.spawn(async move |this, cx| match result.await {
        Ok(()) => {
            if let Some(on_ok) = on_ok {
                cx.update(on_ok);
            }
        }
        Err(error) => {
            let message = crate::db::health::describe(&error);
            // A background write: the launcher may be behind a dialog or
            // another tab, so the toast is what is sure to be seen.
            this.update_in(cx, |this, window, cx| {
                notify_error(window, cx, format!("Error: {message}"));
                this.error = Some(message);
                cx.notify();
            })
            .ok();
        }
    })
    .detach();
}

impl Render for Welcome {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .key_context("Welcome")
            .on_action(cx.listener(Self::on_new_connection))
            .on_action(cx.listener(Self::on_select_previous))
            .on_action(cx.listener(Self::on_select_next))
            .on_action(cx.listener(Self::on_connect_highlighted))
            .on_action(cx.listener(Self::on_edit_highlighted))
            .on_action(cx.listener(Self::on_cancel_connect))
            .on_drop(cx.listener(Self::on_drop_paths))
            .child(self.render_header(cx))
            .when_some(self.error.clone(), |this, error| {
                this.child(self.render_error(&error, cx))
            })
            .child(self.render_body(window, cx))
    }
}

/// The extensions a SQLite database is usually saved under, for a dropped
/// file or a path on the command line.
const SQLITE_EXTENSIONS: &[&str] = &["sqlite", "sqlite3", "db", "db3", "s3db", "sl3"];

/// Whether `path` names a file that is probably a SQLite database.
pub(crate) fn is_sqlite_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            SQLITE_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

/// A new SQLite connection to `path`, named after the file.
fn sqlite_config(path: &std::path::Path) -> Result<ConnectionConfig, String> {
    // Absolute, so a connection saved from `zippa-db data/orders.db` still
    // finds the file when the app is next started from somewhere else.
    let path = std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    // A connection keeps its file as text, so a name that is not valid
    // UTF-8 cannot be kept without changing it into another file's.
    let Some(database) = path.to_str() else {
        return Err(format!(
            "{} cannot be opened: its name is not valid UTF-8",
            path.display()
        ));
    };
    let mut config = ConnectionConfig::new(Engine::Sqlite);
    config.database = database.to_string();
    if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
        config.name = stem.to_string();
    }
    Ok(config)
}

/// Saved connections, most recently connected first, then by name.
fn ordered(connections: &[ConnectionConfig]) -> Vec<&ConnectionConfig> {
    let mut ordered: Vec<&ConnectionConfig> = connections.iter().collect();
    ordered.sort_by(|a, b| match (a.last_connected, b.last_connected) {
        (Some(x), Some(y)) => y
            .cmp(&x)
            .then_with(|| a.display_name().cmp(&b.display_name())),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.display_name().cmp(&b.display_name()),
    });
    ordered
}

/// Whether a connection matches the search text, across name, host, database
/// and engine.
fn matches_query(config: &ConnectionConfig, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let query = query.to_lowercase();
    config.name.to_lowercase().contains(&query)
        || config.host.to_lowercase().contains(&query)
        || config.database.to_lowercase().contains(&query)
        || config.engine.label().to_lowercase().contains(&query)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(name: &str, last_connected: Option<&str>) -> ConnectionConfig {
        ConnectionConfig {
            name: name.to_string(),
            host: "db.internal".into(),
            database: "app".into(),
            last_connected: last_connected
                .map(|when| when.parse::<jiff::Timestamp>().expect("a timestamp")),
            ..ConnectionConfig::new(Engine::Postgres)
        }
    }

    #[test]
    fn ordering_puts_recent_first_then_name() {
        let a = config("alpha", Some("2024-01-01T00:00:00Z"));
        let b = config("beta", Some("2024-01-03T00:00:00Z"));
        let c = config("gamma", None);

        let names: Vec<String> = ordered(&[a, c, b])
            .into_iter()
            .map(|config| config.name.clone())
            .collect();
        assert_eq!(names, ["beta", "alpha", "gamma"]);
    }

    #[test]
    fn search_matches_name_host_database_and_engine() {
        let config = config("Prod DB", None);

        assert!(matches_query(&config, "prod"));
        assert!(matches_query(&config, "internal"));
        assert!(matches_query(&config, "app"));
        assert!(matches_query(&config, "postgres"));
        assert!(!matches_query(&config, "mysql"));
    }

    #[test]
    fn ordering_uses_display_name_when_untitled() {
        let mut a = config("", None);
        a.database = "zebra.sqlite".into();
        a.engine = Engine::Sqlite;
        let mut b = config("", None);
        b.database = "alpha.sqlite".into();
        b.engine = Engine::Sqlite;

        let names: Vec<String> = ordered(&[a, b])
            .into_iter()
            .map(|config| config.display_name())
            .collect();
        assert_eq!(names, ["alpha.sqlite", "zebra.sqlite"]);
    }
}
