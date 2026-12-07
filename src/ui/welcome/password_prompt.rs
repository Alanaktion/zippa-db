//! The small dialog that asks for a saved connection's password when there
//! is none to use: the keychain could not be read, holds no SSH password, or
//! the server turned the stored one down.
//!
//! It names the connection and the user it signs in as, and offers to keep
//! what was typed in the keychain — only once the connection has opened with
//! it, and never when there is no keychain to keep it in. Nothing typed here
//! is written anywhere else.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity, EventEmitter, SharedString, Window, actions, div};

use crate::db::health::Refused;
use crate::db::store::SecretEdits;
use crate::db::{ConnectionConfig, Credentials};
use crate::ui::busy::spinner;

actions!(zippa_db, [PromptCancel]);

/// What the prompt asks for.
pub(crate) struct PromptAsk {
    /// The database password.
    pub password: bool,
    /// The SSH password or key passphrase.
    pub ssh: bool,
    /// Why the keychain cannot keep what is typed, when it cannot.
    pub keychain_unavailable: Option<String>,
    /// What went wrong last time, shown at the top of the prompt.
    pub error: Option<String>,
}

pub(crate) enum PromptEvent {
    /// Connect with these secrets; keep the typed ones when `remember`.
    Connect {
        credentials: Credentials,
        typed: SecretEdits,
        remember: bool,
    },
    Cancelled,
}

pub(crate) struct PasswordPrompt {
    config: ConnectionConfig,
    /// What the keychain did supply, for whichever secret is not asked for.
    known: Credentials,
    password: Option<Entity<InputState>>,
    ssh: Option<Entity<InputState>>,
    remember: bool,
    keychain_unavailable: Option<String>,
    error: Option<String>,
    connecting: bool,
}

impl EventEmitter<PromptEvent> for PasswordPrompt {}

impl PasswordPrompt {
    pub(crate) fn new(
        config: ConnectionConfig,
        known: Credentials,
        ask: PromptAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut boxed = |ask: bool, placeholder: &'static str, cx: &mut Context<Self>| {
            ask.then(|| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(true)
                        .placeholder(placeholder)
                });
                cx.subscribe_in(&input, window, Self::on_input_event)
                    .detach();
                input
            })
        };
        let password = boxed(ask.password, "Password", cx);
        let ssh = boxed(ask.ssh, "SSH password or passphrase", cx);
        Self {
            config,
            known,
            password,
            ssh,
            remember: ask.keychain_unavailable.is_none(),
            keychain_unavailable: ask.keychain_unavailable,
            error: ask.error,
            connecting: false,
        }
    }

    /// Put the caret in the first box.
    pub(crate) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.password.as_ref().or(self.ssh.as_ref()) {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// The server turned `refused` down: ask for it (adding its box if the
    /// prompt did not have one), keep the secrets in `used` that got through,
    /// and say why.
    pub(crate) fn refused(
        &mut self,
        refused: Refused,
        used: Credentials,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.known = used;
        let placeholder = match refused {
            Refused::Password => "Password",
            Refused::Ssh => "SSH password or passphrase",
        };
        let missing = match refused {
            Refused::Password => self.password.is_none(),
            Refused::Ssh => self.ssh.is_none(),
        };
        if missing {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder(placeholder)
            });
            cx.subscribe_in(&input, window, Self::on_input_event)
                .detach();
            input.update(cx, |input, cx| input.focus(window, cx));
            match refused {
                Refused::Password => self.password = Some(input),
                Refused::Ssh => self.ssh = Some(input),
            }
        }
        self.connect_failed(message, cx);
    }

    /// The connect it asked for failed: say why and let the user try again.
    pub(crate) fn connect_failed(&mut self, message: String, cx: &mut Context<Self>) {
        self.connecting = false;
        self.error = Some(message);
        cx.notify();
    }

    fn on_input_event(
        &mut self,
        _input: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.submit(cx);
        }
    }

    fn on_cancel(&mut self, _: &PromptCancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(PromptEvent::Cancelled);
    }

    /// Connect with what was typed.
    pub(crate) fn submit(&mut self, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        let typed = |input: &Option<Entity<InputState>>, cx: &Context<Self>| {
            input
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
        };
        let typed = SecretEdits {
            password: typed(&self.password, cx),
            ssh: typed(&self.ssh, cx),
        };
        let nonempty = |secret: &Option<String>| secret.clone().filter(|s| !s.is_empty());
        let credentials = Credentials {
            password: match &typed.password {
                Some(_) => nonempty(&typed.password),
                None => self.known.password.clone(),
            },
            ssh: match &typed.ssh {
                Some(_) => nonempty(&typed.ssh),
                None => self.known.ssh.clone(),
            },
        };
        self.connecting = true;
        self.error = None;
        cx.notify();
        cx.emit(PromptEvent::Connect {
            credentials,
            typed,
            remember: self.remember && self.keychain_unavailable.is_none(),
        });
    }

    /// Type into the boxes, for a test.
    #[cfg(test)]
    pub(crate) fn type_for_test(
        &mut self,
        password: Option<&str>,
        ssh: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (input, text) in [(&self.password, password), (&self.ssh, ssh)] {
            if let (Some(input), Some(text)) = (input, text) {
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            }
        }
    }

    /// What the prompt shows, for a test: which boxes, the error, and
    /// whether Remember is on offer.
    #[cfg(test)]
    pub(crate) fn shape_for_test(&self) -> (bool, bool, Option<String>, bool) {
        (
            self.password.is_some(),
            self.ssh.is_some(),
            self.error.clone(),
            self.keychain_unavailable.is_none(),
        )
    }

    fn render_field(
        &self,
        label: &'static str,
        input: &Entity<InputState>,
        id: &'static str,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(Input::new(input).id(id).disabled(self.connecting))
    }
}

impl Render for PasswordPrompt {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let config = &self.config;
        let who = if config.username.trim().is_empty() {
            config.display_name()
        } else {
            format!("{} as {}", config.display_name(), config.username.trim())
        };
        let ssh_who = config.ssh.username.trim().to_string();

        v_flex()
            .key_context("PasswordPrompt")
            .on_action(cx.listener(Self::on_cancel))
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .child(SharedString::from(format!("Sign in to {who}."))),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    h_flex()
                        .id("prompt-error")
                        .items_start()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(cx.theme().danger)
                                .child(format!("Error: {error}")),
                        )
                        .child(
                            crate::ui::copy_error_button("copy-prompt-error", error).flex_none(),
                        ),
                )
            })
            .when_some(self.password.clone(), |this, input| {
                this.child(self.render_field("Password", &input, "prompt-password", cx))
            })
            .when_some(self.ssh.clone(), |this, input| {
                let label = if ssh_who.is_empty() {
                    "SSH password or passphrase"
                } else {
                    "SSH password or passphrase for the jump host"
                };
                this.child(self.render_field(label, &input, "prompt-ssh", cx))
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Checkbox::new("prompt-remember")
                            .label("Remember in keychain")
                            .checked(self.remember && self.keychain_unavailable.is_none())
                            .disabled(self.keychain_unavailable.is_some() || self.connecting)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.remember = *checked;
                                cx.notify();
                            })),
                    )
                    .when_some(self.keychain_unavailable.clone(), |this, reason| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "The keychain cannot be used, so what you type is used \
                                     this once and not saved: {reason}"
                                )),
                        )
                    }),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .when(self.connecting, |this| {
                        this.child(spinner(cx)).child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child("Connecting…"),
                        )
                    })
                    .child(
                        Button::new("prompt-cancel")
                            .outline()
                            .small()
                            .label("Cancel")
                            .tooltip_with_action("Cancel", &PromptCancel, Some("PasswordPrompt"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_cancel(&PromptCancel, window, cx)
                            })),
                    )
                    .child(
                        Button::new("prompt-connect")
                            .primary()
                            .small()
                            .label("Connect")
                            .disabled(self.connecting)
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
    }
}
