//! The keepalive: a ping on an interval (Settings › Editor › Connections),
//! so a connection the server dropped while nothing was running is noticed
//! then, rather than by the next query. See `db::keepalive` for what a ping
//! is and why it never opens a connection for its own sake.
//!
//! The pings run on the database runtime like any other work, are never
//! logged, and change nothing on screen unless what they found changed: a
//! session whose connection is fine is not redrawn by them. They stand down
//! while a database switch or a reconnect is under way, and while the last
//! round is still out, so they never race the Reconnect path or pile up
//! behind a server that has stopped answering.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme, Sizable};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity};

use crate::db::{Keepalive, PinnedConnection, PinnedKeepalive, TxnState, runtime};
use crate::settings::Settings;

use super::panel::SessionPanel;
use super::tab::Status;
use super::{Reconnect, Session};

/// How often the loop looks at the setting again while the keepalive is
/// off, so turning it back on takes effect without reopening the session.
const OFF_RECHECK: Duration = Duration::from_secs(30);

/// What one round of pings found: the pool's answer, and each query tab's
/// connection that turned out to be dropped.
pub(crate) struct KeepaliveRound {
    pub(crate) pool: Keepalive,
    pub(crate) dropped_pins: Vec<(PinnedConnection, TxnState)>,
}

impl Session {
    /// Start the loop; it ends with the session, which holds its task.
    pub(super) fn start_keepalive(&mut self, cx: &mut Context<Self>) {
        self.keepalive_loop = Some(cx.spawn(async move |this, cx| {
            loop {
                let seconds = cx.update(|cx| Settings::global(cx).keepalive_seconds);
                let wait = match seconds {
                    0 => OFF_RECHECK,
                    seconds => Duration::from_secs(u64::from(seconds)),
                };
                cx.background_executor().timer(wait).await;
                // Read again: the setting may have been turned off during the
                // wait.
                if cx.update(|cx| Settings::global(cx).keepalive_seconds) == 0 {
                    continue;
                }
                if this.update(cx, |this, cx| this.keepalive_tick(cx)).is_err() {
                    return;
                }
            }
        }));
    }

    /// Send one round of pings, unless one is still out or the connection
    /// is being replaced.
    pub(super) fn keepalive_tick(&mut self, cx: &mut Context<Self>) {
        if self.keepalive_in_flight || self.switching || self.reconnecting {
            return;
        }

        let connection = self.connection.clone();
        let pinged = Arc::clone(&connection);
        let probe = self.link_lost.is_some();
        let pins = self.distinct_pins(cx);
        let task = runtime::spawn(async move {
            let pool = connection.keepalive(probe).await;
            let mut dropped_pins = Vec::new();
            for pin in pins {
                if let PinnedKeepalive::Lost { transaction } = pin.keepalive().await {
                    dropped_pins.push((pin, transaction));
                }
            }
            KeepaliveRound { pool, dropped_pins }
        });

        self.keepalive_in_flight = true;
        cx.spawn(async move |this, cx| {
            let round = task.await;
            this.update(cx, |this, cx| {
                this.keepalive_in_flight = false;
                // A reconnect or switch that landed while the pings were out
                // has replaced the connection they were about; what they
                // found says nothing about the new one.
                if !Arc::ptr_eq(&this.connection, &pinged) {
                    return;
                }
                if let Ok(round) = round {
                    this.note_keepalive(round, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Every query tab's connection, each once: with the shared-session
    /// setting on, several tabs hold the same one.
    fn distinct_pins(&self, cx: &App) -> Vec<PinnedConnection> {
        let mut pins: Vec<PinnedConnection> = Vec::new();
        let held = self
            .panels
            .iter()
            .filter_map(|panel| panel.read(cx).pinned_clone())
            .chain(self.shared_pin.clone());
        for pin in held {
            if !pins.iter().any(|known| known.is_clone_of(&pin)) {
                pins.push(pin);
            }
        }
        pins
    }

    /// Put what a round found on screen, touching nothing that has not
    /// changed.
    pub(crate) fn note_keepalive(&mut self, round: KeepaliveRound, cx: &mut Context<Self>) {
        let lost = match round.pool {
            Keepalive::Lost(message) => Some(message),
            Keepalive::Alive | Keepalive::Replaced => None,
            // Nothing was asked, so nothing is known that was not before.
            Keepalive::Skipped => self.link_lost.clone(),
        };
        if lost != self.link_lost {
            self.link_lost = lost;
            cx.notify();
        }

        for (pin, transaction) in round.dropped_pins {
            let message = dropped_pin_message(transaction);
            for panel in self.panels_on(&pin, cx) {
                panel.update(cx, |panel, cx| {
                    panel.set_status(Status::Error(message.clone()));
                    cx.notify();
                });
            }
        }
    }

    fn panels_on(&self, pin: &PinnedConnection, cx: &App) -> Vec<Entity<SessionPanel>> {
        self.panels
            .iter()
            .filter(|panel| panel.read(cx).pinned_is(pin))
            .cloned()
            .collect()
    }

    /// The title bar's word that the connection is lost, beside its name; a
    /// button, since Reconnect is what to do about it.
    pub(crate) fn render_link_badge(session: &Entity<Session>, cx: &App) -> Option<AnyElement> {
        let message = session.read(cx).link_lost.clone()?;
        let session = session.downgrade();
        Some(
            Button::new("connection-lost")
                .outline()
                .xsmall()
                .flex_none()
                .text_color(cx.theme().danger)
                .icon(gpui_kit::assets::IconName::TriangleAlert)
                .label("Connection lost")
                .tooltip_with_action(
                    format!("Error: {message} Click to reconnect."),
                    &Reconnect,
                    Some("Session"),
                )
                .on_click(move |_, window, cx| {
                    session
                        .update(cx, |session, cx| session.request_reconnect(window, cx))
                        .ok();
                })
                .into_any_element(),
        )
    }
}

/// What a query tab says when the server dropped its connection.
fn dropped_pin_message(transaction: TxnState) -> String {
    let lost = if transaction.is_open() {
        "The server closed this tab's connection, and the transaction it had open was rolled back."
    } else {
        "The server closed this tab's connection."
    };
    format!("{lost} The next run opens a fresh one.")
}
