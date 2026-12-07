//! One saved connection, rendered as a card on the welcome screen.
//!
//! The card is the connect target (a full-width [`Button`]) with a leading bar
//! in the connection's colour, a title, the connection target, its engine, and
//! a trailing `…` menu for the edit/duplicate/delete commands. The colour's
//! name is in the card's accessibility label.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme, Disableable, Selectable, Sizable, Size, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, SharedString, div, px};
use uuid::Uuid;

use crate::db::ConnectionConfig;
use crate::ui::busy::busy_label;
use crate::ui::{engine_color, engine_icon};

use super::{CancelConnect, Welcome};

/// Render one connection card. All of its commands run on `this`.
///
/// `highlighted` marks the card Enter in the search box connects to: a ring
/// around it, two pixels wide, and the button's selected fill, so it is not
/// told by one colour alone.
pub(super) fn render_card(
    this: &Welcome,
    config: &ConnectionConfig,
    highlighted: bool,
    cx: &mut Context<Welcome>,
) -> gpui_kit::AnyElement {
    let id = config.id;
    let connecting = this.is_connecting(&id);
    let name = config.display_name();
    let bar = config
        .color
        .map(|color| color.hsla(cx))
        .unwrap_or_else(|| cx.theme().muted);
    let weak = cx.entity().downgrade();
    // The click handler is `'static`, so it owns its copy rather than
    // borrowing the list this card is rendered from.
    let connect = config.clone();

    // The ring's outer pixel is this wrapper's padding, kept (transparent)
    // on every card so the highlight moving does not shift the list.
    let ring = cx.theme().ring;
    div()
        .id(SharedString::from(format!("card-{id}")))
        .rounded_lg()
        .p_px()
        .when(highlighted, |this| this.bg(ring))
        .child(
            div()
                .rounded_md()
                .border_1()
                .border_color(if highlighted { ring } else { cx.theme().border })
                .bg(cx.theme().background)
                .overflow_hidden()
                .child(
                    h_flex()
                        .items_stretch()
                        // The connection's colour, four pixels down the leading edge.
                        .child(div().flex_none().w(px(4.)).bg(bar))
                        .child(
                            Button::new(SharedString::from(format!("connect-{id}")))
                                .ghost()
                                .flex_1()
                                .min_w_0()
                                // A fixed size would impose the button's own height and
                                // clip the multi-line card; a custom size only adds a
                                // little horizontal padding and lets the content set the
                                // row's height.
                                .with_size(Size::Size(px(0.)))
                                .selected(highlighted)
                                .disabled(connecting)
                                .accessibility_label(card_label(config))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.connect_saved_with_confirmation(
                                        connect.clone(),
                                        window,
                                        cx,
                                    )
                                }))
                                .child(card_body(config, connecting, cx)),
                        )
                        .child(
                            h_flex()
                                .px_2()
                                .gap_1()
                                // While it connects, the card offers to stop: an
                                // unreachable host otherwise means waiting out the
                                // network's own timeout.
                                .when(connecting, |this| {
                                    this.child(
                                        Button::new(SharedString::from(format!("cancel-{id}")))
                                            .outline()
                                            .xsmall()
                                            .label("Cancel")
                                            .accessibility_label(format!(
                                                "Cancel connecting to {name}"
                                            ))
                                            .tooltip_with_action(
                                                "Stop connecting",
                                                &CancelConnect,
                                                Some("Welcome"),
                                            )
                                            .on_click(cx.listener(|this, _, _window, cx| {
                                                this.cancel_connect(cx)
                                            })),
                                    )
                                })
                                .child(actions_button(id, &name, &weak)),
                        ),
                ),
        )
        .into_any_element()
}

/// The text inside the connect button: name, target, and the meta line.
fn card_body(config: &ConnectionConfig, connecting: bool, cx: &App) -> impl IntoElement {
    v_flex()
        .w_full()
        .min_w_0()
        .gap_0p5()
        .py_2()
        .px_3()
        .child(if connecting {
            busy_label("Connecting…", cx.theme().foreground).into_any_element()
        } else {
            div()
                .text_sm()
                .truncate()
                .child(config.display_name())
                .into_any_element()
        })
        .child(
            div()
                .text_xs()
                .truncate()
                .text_color(cx.theme().muted_foreground)
                .child(subtitle(config)),
        )
        .child(
            h_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_1()
                        // The engine's logo in its own colour; the label beside
                        // it names the engine, so the mark is never the only cue.
                        .child(
                            engine_icon(config.engine)
                                .flex_none()
                                .size_3p5()
                                .text_color(engine_color(config.engine, cx)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(config.engine.label()),
                        ),
                )
                .children(crate::ui::safety::safety_badge(
                    SharedString::from(format!("safety-{}", config.id)),
                    config.safety,
                    cx,
                ))
                .when_some(config.last_connected, |this, when| {
                    this.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(connected_label(when, jiff::Timestamp::now())),
                    )
                }),
        )
}

/// What a screen reader says for the card: the name, the engine, the
/// colour's name and the safety mode, when they are set.
pub(super) fn card_label(config: &ConnectionConfig) -> String {
    let mut label = format!("{}, {}", config.display_name(), config.engine.label());
    if let Some(color) = config.color {
        label.push_str(", ");
        label.push_str(color.label());
    }
    if let Some(mode) = crate::ui::safety::badge_label(config.safety) {
        label.push_str(", ");
        label.push_str(mode);
    }
    label
}

/// The trailing `…` menu: Edit, Duplicate, Delete.
fn actions_button(
    id: Uuid,
    name: &str,
    welcome: &gpui_kit::WeakEntity<Welcome>,
) -> impl IntoElement {
    let welcome = welcome.clone();

    Button::new(SharedString::from(format!("actions-{id}")))
        .ghost()
        .xsmall()
        .icon(IconName::Ellipsis)
        .accessibility_label(format!("Actions for {name}"))
        .tooltip("Actions")
        .dropdown_menu(move |menu, _window, _cx| {
            let edit = welcome.clone();
            let duplicate = welcome.clone();
            let delete = welcome.clone();

            menu.item(PopupMenuItem::new("Edit").icon(IconName::Pencil).on_click(
                move |_, window, cx| {
                    if let Some(welcome) = edit.clone().upgrade() {
                        welcome.update(cx, |this, cx| this.edit(id, window, cx));
                    }
                },
            ))
            .item(
                PopupMenuItem::new("Duplicate")
                    .icon(IconName::Copy)
                    .on_click(move |_, window, cx| {
                        if let Some(welcome) = duplicate.clone().upgrade() {
                            welcome.update(cx, |this, cx| this.duplicate(id, window, cx));
                        }
                    }),
            )
            .item(PopupMenuItem::new("Delete").icon(IconName::Trash).on_click(
                move |_, window, cx| {
                    if let Some(welcome) = delete.clone().upgrade() {
                        welcome.update(cx, |this, cx| this.delete(id, window, cx));
                    }
                },
            ))
        })
}

/// `localhost:5432/app`, or the file path for SQLite, middle-truncated.
pub(super) fn subtitle(config: &ConnectionConfig) -> String {
    if config.engine.is_file_based() {
        middle_truncate(&config.file_target(&config.database), 40)
    } else {
        format!("{}:{}/{}", config.host, config.port, config.database)
    }
}

/// Keep both ends of a long path so the file name still reads.
pub(super) fn middle_truncate(path: &str, max_chars: usize) -> String {
    let count = path.chars().count();
    if count <= max_chars {
        return path.to_string();
    }
    let keep = (max_chars.saturating_sub(1)) / 2;
    let start: String = path.chars().take(keep).collect();
    let end: String = path
        .chars()
        .rev()
        .take(keep)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{start}…{end}")
}

/// "Connected 2 h ago", with the unit picked to stay short.
pub(super) fn connected_label(when: jiff::Timestamp, now: jiff::Timestamp) -> String {
    let minutes = (now - when).as_secs() / 60;
    if minutes < 1 {
        "Connected just now".to_string()
    } else if minutes < 60 {
        format!("Connected {minutes} min ago")
    } else if minutes < 60 * 24 {
        format!("Connected {} h ago", minutes / 60)
    } else {
        format!("Connected {} d ago", minutes / (60 * 24))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn middle_truncate_keeps_both_ends() {
        assert_eq!(middle_truncate("/short.db", 40), "/short.db");
        let path = "/a/very/long/path/to/a/database/file.sqlite";
        let truncated = middle_truncate(path, 20);
        assert!(truncated.chars().count() <= 20);
        assert!(truncated.ends_with("e.sqlite") || truncated.ends_with("file.sqlite"));
        assert!(truncated.contains('…'));
    }

    #[test]
    fn connected_label_picks_a_unit() {
        let now: jiff::Timestamp = "2024-01-02T03:04:05Z".parse().expect("a timestamp");
        assert_eq!(
            connected_label("2024-01-02T03:03:05Z".parse().expect("a timestamp"), now),
            "Connected 1 min ago"
        );
        assert_eq!(
            connected_label("2024-01-02T01:04:05Z".parse().expect("a timestamp"), now),
            "Connected 2 h ago"
        );
    }
}
