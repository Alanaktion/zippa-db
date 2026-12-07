//! The safety-mode badge: a connection's [`SafetyMode`] in words and an icon,
//! shown on its launcher card and beside its name in the title bar, so a
//! read-only or auto-apply session can be told apart at a glance.
//!
//! The default, *Staged edits*, gets no badge: the badge is there to flag a
//! connection that behaves differently from the rest.

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, h_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ElementId, div};

use crate::db::SafetyMode;

/// The badge's text, or `None` for the default mode, which has none.
pub fn badge_label(mode: SafetyMode) -> Option<&'static str> {
    (mode != SafetyMode::Staged).then(|| mode.label())
}

/// The icon beside the words, so the mode is never told by text colour alone
/// nor by an icon alone.
fn badge_icon(mode: SafetyMode) -> IconName {
    match mode {
        SafetyMode::ReadOnly => IconName::Lock,
        SafetyMode::ConfirmWrites => IconName::ShieldCheck,
        SafetyMode::Staged => IconName::Pencil,
        SafetyMode::AutoApply => IconName::Zap,
    }
}

/// The badge for `mode`, with the mode's description as its tooltip; `None`
/// for the default mode.
pub fn safety_badge(id: impl Into<ElementId>, mode: SafetyMode, cx: &App) -> Option<AnyElement> {
    let label = badge_label(mode)?;
    let description = mode.description();
    // Auto-apply is the one that writes without asking, so it takes the
    // warning colour; the words and the icon still carry it on their own.
    let color = if mode.auto_applies() {
        cx.theme().warning
    } else {
        cx.theme().muted_foreground
    };
    Some(
        h_flex()
            .id(id)
            .test_support()
            .flex_none()
            .gap_1()
            .px_1p5()
            .rounded_sm()
            .border_1()
            .border_color(color.opacity(0.5))
            .text_xs()
            .text_color(color)
            .child(Icon::new(badge_icon(mode)).xsmall().flex_none())
            .child(div().flex_none().child(label))
            .tooltip(move |window, cx| Tooltip::new(description).build(window, cx))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_mode_other_than_the_default_has_a_badge() {
        assert_eq!(badge_label(SafetyMode::Staged), None);
        assert_eq!(badge_label(SafetyMode::ReadOnly), Some("Read-only"));
        assert_eq!(
            badge_label(SafetyMode::ConfirmWrites),
            Some("Confirm writes")
        );
        assert_eq!(badge_label(SafetyMode::AutoApply), Some("Auto-apply"));
    }
}
