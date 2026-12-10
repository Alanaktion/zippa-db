//! The SQL preview: the statements Apply would send, shown read-only above
//! the footer before they run.
//!
//! The text is rebuilt from the staged state each time the view draws while
//! the preview is open, through the same `build_write` Apply uses, so it can
//! never drift from what would run. On a connection that confirms writes,
//! the write waiting for an answer is shown instead: that is what Apply in
//! the banner will send.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::{ActiveTheme, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Window, div, px};

use crate::db::Engine;
use crate::db::query::Cell;
use crate::db::sql::quote_literal_for;

use super::{PreviewEdits, TableView};

/// A bound value longer than this is cut in the preview, so a staged file's
/// hex does not bury the statements around it.
const VALUE_PREVIEW_CHARS: usize = 200;

impl TableView {
    /// Open or close the preview.
    pub(super) fn toggle_sql_preview(&mut self, cx: &mut Context<Self>) {
        if self.show_sql {
            self.show_sql = false;
        } else {
            // Whatever is half-typed is staged first, as Apply does, so the
            // preview shows it.
            self.grid.update(cx, |grid, cx| grid.commit_editor(cx));
            self.show_sql = true;
        }
        cx.notify();
    }

    pub(super) fn on_preview_edits(
        &mut self,
        _: &PreviewEdits,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.show_sql && !self.has_staged_edits(cx) && self.confirming.is_none() {
            return;
        }
        self.toggle_sql_preview(cx);
    }

    /// The preview's text as things stand, or `None` when there is nothing
    /// to show and the preview should close.
    pub(super) fn sql_preview_text(&self, cx: &gpui_kit::App) -> Option<String> {
        let engine = self.connection.config.engine;
        if let Some(write) = &self.confirming {
            return Some(preview_text(engine, &write.statements));
        }
        match self.build_write(None, cx) {
            Ok(Some(write)) => Some(preview_text(engine, &write.statements)),
            Ok(None) => None,
            Err(message) => Some(format!("-- Error: {message}")),
        }
    }

    /// Bring the preview's text up to date, closing it once nothing is
    /// staged. Called while drawing, so every change to the staged rows —
    /// a typed cell, a deletion, a discard, a write — shows without each
    /// path having to remember the preview.
    pub(super) fn sync_sql_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_sql {
            return;
        }
        let Some(text) = self.sql_preview_text(cx) else {
            self.show_sql = false;
            return;
        };
        if text != self.sql_preview_shown {
            self.sql_preview_shown = text.clone();
            self.sql_preview
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    pub(super) fn render_sql_preview(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.sql_preview_shown.matches(";\n").count()
            + usize::from(self.sql_preview_shown.ends_with(';'));
        let heading = match (self.confirming.is_some(), count) {
            (true, 1) => "The statement Apply will run".to_string(),
            (true, n) => format!("The {n} statements Apply will run, in order"),
            (false, 1) => "The statement Apply would run".to_string(),
            (false, n) => format!("The {n} statements Apply would run, in order"),
        };

        v_flex()
            .flex_none()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .px_3()
                    .py_1()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(heading),
                    )
                    .child(
                        Button::new("close-sql-preview")
                            .ghost()
                            .xsmall()
                            .label("Hide SQL")
                            .tooltip_with_action(
                                "Hide the statements",
                                &PreviewEdits,
                                Some("TableView"),
                            )
                            .on_click(
                                cx.listener(|this, _, _window, cx| this.toggle_sql_preview(cx)),
                            ),
                    ),
            )
            .child(
                Textarea::new(&self.sql_preview)
                    .flex_none()
                    .mx_3()
                    .mb_2()
                    .h(px(140.))
                    .readonly(true)
                    .font_family(crate::settings::grid_font(cx)),
            )
    }
}

/// The statements as text: each one as it is sent, placeholders and all,
/// followed by a comment giving the values bound to it. Values are bound as
/// text, so each is shown as a quoted string (or `NULL`), whatever the
/// column's type; a cast in the statement turns it into the column's type.
pub(super) fn preview_text(engine: Engine, statements: &[(String, Vec<Cell>)]) -> String {
    statements
        .iter()
        .map(|(sql, params)| {
            let mut text = format!("{sql};");
            if !params.is_empty() {
                text.push('\n');
                text.push_str(&bound_values(engine, params));
            }
            text
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `-- $1 = 'Ada', $2 = '7'` on Postgres; `-- values: 'Ada', '7'` where
/// placeholders are a bare `?`, which go in the order they appear.
fn bound_values(engine: Engine, params: &[Cell]) -> String {
    let values = params.iter().map(|value| shown_value(engine, value));
    match engine {
        Engine::Postgres => {
            let values: Vec<String> = values
                .enumerate()
                .map(|(index, value)| format!("${} = {value}", index + 1))
                .collect();
            format!("-- {}", values.join(", "))
        }
        Engine::MySql | Engine::Sqlite => {
            format!("-- values: {}", values.collect::<Vec<_>>().join(", "))
        }
    }
}

/// One bound value as the comment shows it: on one line, so it stays inside
/// the comment, and cut short past [`VALUE_PREVIEW_CHARS`] with its length.
fn shown_value(engine: Engine, value: &Cell) -> String {
    let Some(value) = value else {
        return "NULL".to_string();
    };
    let one_line = value
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    let length = value.chars().count();
    if length > VALUE_PREVIEW_CHARS {
        let cut: String = one_line.chars().take(VALUE_PREVIEW_CHARS).collect();
        return format!(
            "{}… ({} characters)",
            quote_literal_for(engine, &cut),
            crate::db::result_label::grouped(length as u64)
        );
    }
    if one_line == *value {
        quote_literal_for(engine, value)
    } else {
        // Escapes are spelled out so the comment stays on one line; the
        // value itself is sent as typed.
        format!("{} (escaped)", quote_literal_for(engine, &one_line))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_statement_is_followed_by_its_values_in_order() {
        let statements = vec![
            (
                "update \"t\" set \"name\" = cast($1 as TEXT) where \"id\" = cast($2 as INT4)"
                    .to_string(),
                vec![Some("O'Brien".to_string()), Some("7".to_string())],
            ),
            (
                "insert into \"t\" (\"name\", \"at\") values (cast($1 as TEXT), NOW())".to_string(),
                vec![None],
            ),
            (
                "delete from \"t\" where \"id\" = cast($1 as INT4)".to_string(),
                vec![Some("8".into())],
            ),
        ];
        assert_eq!(
            preview_text(Engine::Postgres, &statements),
            "update \"t\" set \"name\" = cast($1 as TEXT) where \"id\" = cast($2 as INT4);\n\
             -- $1 = 'O''Brien', $2 = '7'\n\n\
             insert into \"t\" (\"name\", \"at\") values (cast($1 as TEXT), NOW());\n\
             -- $1 = NULL\n\n\
             delete from \"t\" where \"id\" = cast($1 as INT4);\n\
             -- $1 = '8'"
        );
    }

    #[test]
    fn question_mark_engines_list_values_in_order() {
        let statements = vec![(
            "update `t` set `path` = ? where `id` = ?".to_string(),
            vec![Some("C:\\tmp".to_string()), Some("1".to_string())],
        )];
        assert_eq!(
            preview_text(Engine::MySql, &statements),
            "update `t` set `path` = ? where `id` = ?;\n-- values: 'C:\\\\tmp', '1'"
        );
        let statements = vec![("insert into \"t\" default values".to_string(), vec![])];
        assert_eq!(
            preview_text(Engine::Sqlite, &statements),
            "insert into \"t\" default values;"
        );
    }

    #[test]
    fn a_value_stays_on_one_line_and_a_long_one_is_cut() {
        assert_eq!(
            shown_value(Engine::Sqlite, &Some("a\nb".into())),
            "'a\\nb' (escaped)"
        );
        let long = "x".repeat(5_000);
        let shown = shown_value(Engine::Postgres, &Some(long));
        assert!(shown.starts_with("'xxx"));
        assert!(shown.ends_with("x'… (5,000 characters)"), "{shown}");
        assert!(!shown.contains('\n'));
    }
}
