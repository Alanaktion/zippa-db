//! Drawing the Import CSV dialog.

use gpui_kit::base::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::select::Select;
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Hsla, SharedString, Window, div, px};

use super::{CHECK_ROWS, CloseCsvImport, CsvImportView, FIXED_VALUE, Mode, PREVIEW_ROWS, State};
use crate::db::import::mapping::{OnConflict, Problem, Source, TableImport};
use crate::db::import::table::{TableSummary, rows};
use crate::db::{Engine, OnError};
use crate::ui::busy;

/// A small heading over a part of the form.
fn heading(text: &'static str, cx: &Context<CsvImportView>) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

fn muted(text: impl Into<SharedString>, cx: &Context<CsvImportView>) -> gpui_kit::Div {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

/// A problem, in words — never colour alone.
fn error_line(text: impl Into<SharedString>, color: Hsla) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(color)
        .child(format!("Error: {}", text.into()))
}

/// A cell of the preview.
fn cell(value: Option<String>, cx: &Context<CsvImportView>) -> impl IntoElement {
    let base = div()
        .w(px(130.))
        .flex_shrink_0()
        .px_1()
        .text_xs()
        .truncate();
    match value {
        Some(value) => base.child(value.replace('\n', "⏎")),
        None => base
            .italic()
            .text_color(cx.theme().muted_foreground)
            .child("NULL"),
    }
}

impl CsvImportView {
    fn render_file(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let details = match (&self.sample, &self.sample_error) {
            (_, Some(error)) => error_line(error.clone(), cx.theme().danger).into_any_element(),
            (None, None) => busy::busy_label("Reading the file…", cx.theme().muted_foreground)
                .into_any_element(),
            (Some(sample), None) => {
                let estimate = sample.estimated_rows();
                let count = if sample.truncated {
                    format!("about {}", rows(estimate))
                } else {
                    rows(estimate)
                };
                let mut text = format!(
                    "{} · {} · {} column{}",
                    bytes(sample.total_bytes),
                    count,
                    sample.headers.len(),
                    if sample.headers.len() == 1 { "" } else { "s" }
                );
                if sample.compression != crate::db::import::Compression::None {
                    text.push_str(&format!(" · {}", sample.compression.label()));
                }
                if sample.ragged > 0 {
                    text.push_str(&format!(
                        " · {} in the first {} ha{} a different number of fields",
                        rows(sample.ragged as u64),
                        sample.rows.len(),
                        if sample.ragged == 1 { "s" } else { "ve" }
                    ));
                }
                muted(text, cx).into_any_element()
            }
        };

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(div().text_sm().child(self.file_name.clone()))
                    .child(details),
            )
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .items_center()
                    .child(labelled(
                        "Delimiter",
                        Select::new(&self.delimiter)
                            .id("csv-delimiter")
                            .xsmall()
                            .accessibility_label("Field delimiter"),
                        110.,
                        cx,
                    ))
                    .child(labelled(
                        "Encoding",
                        Select::new(&self.encoding)
                            .id("csv-encoding")
                            .xsmall()
                            .accessibility_label("Text encoding"),
                        190.,
                        cx,
                    ))
                    .child(labelled(
                        "Empty fields become",
                        Select::new(&self.empty)
                            .id("csv-empty")
                            .xsmall()
                            .accessibility_label("What an empty field becomes"),
                        250.,
                        cx,
                    ))
                    .child(labelled(
                        "NULL marker",
                        Input::new(&self.null_marker)
                            .id("csv-null-marker")
                            .aria_label("Text that means NULL, such as \\N")
                            .xsmall(),
                        90.,
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(
                        Checkbox::new("csv-header")
                            .label("First row is a header")
                            .checked(self.options.has_header)
                            .on_click(cx.listener(|this, checked: &bool, window, cx| {
                                this.set_has_header(*checked, window, cx)
                            })),
                    )
                    .child(
                        Checkbox::new("csv-trim")
                            .label("Trim spaces around values")
                            .checked(self.trim)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.trim = *checked;
                                this.outcome = None;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_target(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = match self.mode {
            Mode::Existing => 0,
            Mode::New => 1,
        };
        h_flex()
            .gap_3()
            .items_center()
            .child(
                div().flex_none().child(
                    RadioGroup::horizontal("csv-target-mode")
                        .selected_index(Some(selected))
                        .on_change(cx.listener(|this, index: &usize, window, cx| {
                            let mode = if *index == 0 {
                                Mode::Existing
                            } else {
                                Mode::New
                            };
                            this.set_mode(mode, window, cx);
                        }))
                        .child(
                            Radio::new("csv-target-existing")
                                .label("Existing table")
                                .disabled(self.tables.is_empty()),
                        )
                        .child(Radio::new("csv-target-new").label("New table")),
                ),
            )
            .child(match self.mode {
                Mode::Existing => div()
                    .w(px(280.))
                    .child(
                        Select::new(&self.table)
                            .id("csv-table")
                            .xsmall()
                            .placeholder("table")
                            .accessibility_label("Table to import into"),
                    )
                    .into_any_element(),
                Mode::New => div()
                    .w(px(280.))
                    .child(
                        Input::new(&self.new_name)
                            .id("csv-new-name")
                            .aria_label("New table name")
                            .xsmall(),
                    )
                    .into_any_element(),
            })
    }

    fn render_columns(
        &self,
        plan: Option<&TableImport>,
        problems: &[Problem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.mode == Mode::Existing {
            if self.columns_loading {
                return busy::busy_label(
                    "Reading the table's columns…",
                    cx.theme().muted_foreground,
                )
                .into_any_element();
            }
            if let Some(error) = &self.columns_error {
                return error_line(error.clone(), cx.theme().danger).into_any_element();
            }
        }
        let first = self.sample.as_ref().and_then(|sample| sample.rows.first());
        let column_problem = |index: usize| {
            problems
                .iter()
                .find(|problem| problem.column == Some(index))
                .map(|problem| problem.message.clone())
        };

        match self.mode {
            Mode::Existing => {
                let rows = self.existing.iter().enumerate().map(|(index, row)| {
                    let source = plan
                        .and_then(|plan| plan.columns.get(index))
                        .map(|(_, source)| source.clone())
                        .unwrap_or(Source::Skip);
                    let sample = match &source {
                        Source::Field(field) => first
                            .and_then(|record| record.fields.get(*field))
                            .map(|value| format!("e.g. {}", value.replace('\n', "⏎"))),
                        Source::Constant(_) => None,
                        Source::Skip if row.column.generated => {
                            Some("computed by the server".into())
                        }
                        Source::Skip if row.column.has_default => Some("server default".into()),
                        Source::Skip => Some("NULL".into()),
                    };
                    let mut badges = Vec::new();
                    if row.column.primary_key {
                        badges.push("key");
                    }
                    if row.column.required() {
                        badges.push("required");
                    } else if row.column.generated {
                        badges.push("generated");
                    } else if row.column.has_default {
                        badges.push("has default");
                    }
                    let fixed = row
                        .source
                        .read(cx)
                        .selected_index(cx)
                        .is_some_and(|selected| selected.row == FIXED_VALUE);
                    v_flex()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    v_flex()
                                        .w(px(220.))
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .text_sm()
                                                .truncate()
                                                .child(row.column.name.clone()),
                                        )
                                        .child(
                                            muted(
                                                if badges.is_empty() {
                                                    row.column.type_name.clone()
                                                } else {
                                                    format!(
                                                        "{} · {}",
                                                        row.column.type_name,
                                                        badges.join(", ")
                                                    )
                                                },
                                                cx,
                                            )
                                            .truncate(),
                                        ),
                                )
                                .child(
                                    div().w(px(200.)).flex_shrink_0().child(
                                        Select::new(&row.source)
                                            .id(("csv-source", index))
                                            .xsmall()
                                            .accessibility_label(format!(
                                                "Source for column {}",
                                                row.column.name
                                            )),
                                    ),
                                )
                                .when(fixed, |this| {
                                    this.child(
                                        div().w(px(140.)).flex_shrink_0().child(
                                            Input::new(&row.constant)
                                                .id(("csv-constant", index))
                                                .aria_label(format!(
                                                    "Fixed value for column {}",
                                                    row.column.name
                                                ))
                                                .xsmall(),
                                        ),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(muted(sample.unwrap_or_default(), cx).truncate()),
                                ),
                        )
                        .when_some(column_problem(index), |this, message| {
                            this.child(error_line(message, cx.theme().danger))
                        })
                });
                v_flex()
                    .gap_2()
                    .children(rows)
                    .child(
                        h_flex().child(
                            Button::new("csv-auto-map")
                                .ghost()
                                .xsmall()
                                .label("Match columns by name again")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.auto_map_again(window, cx)
                                })),
                        ),
                    )
                    .into_any_element()
            }
            Mode::New => {
                // Problems are indexed over the included columns only.
                let mut included = 0usize;
                let new_rows = self.new_rows.iter().enumerate().map(|(index, row)| {
                    let problem = if row.include {
                        included += 1;
                        column_problem(included - 1)
                    } else {
                        None
                    };
                    let header = self
                        .sample
                        .as_ref()
                        .and_then(|sample| sample.headers.get(row.field))
                        .cloned()
                        .unwrap_or_default();
                    let sample = first
                        .and_then(|record| record.fields.get(row.field))
                        .map(|value| format!("e.g. {}", value.replace('\n', "⏎")))
                        .unwrap_or_default();
                    v_flex()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Checkbox::new(("csv-include", index))
                                        .accessibility_label(format!("Import field {header}"))
                                        .checked(row.include)
                                        .on_click(cx.listener(
                                            move |this, checked: &bool, _, cx| {
                                                if let Some(row) = this.new_rows.get_mut(index) {
                                                    row.include = *checked;
                                                }
                                                this.outcome = None;
                                                cx.notify();
                                            },
                                        )),
                                )
                                .child(
                                    div().w(px(190.)).flex_shrink_0().child(
                                        Input::new(&row.name)
                                            .id(("csv-new-column", index))
                                            .aria_label(format!("Column name for field {header}"))
                                            .xsmall()
                                            .disabled(!row.include),
                                    ),
                                )
                                .child(
                                    div().w(px(170.)).flex_shrink_0().child(
                                        Input::new(&row.type_name)
                                            .id(("csv-new-type", index))
                                            .aria_label(format!("Column type for field {header}"))
                                            .xsmall()
                                            .disabled(!row.include),
                                    ),
                                )
                                .child(
                                    Checkbox::new(("csv-key", index))
                                        .label("Key")
                                        .accessibility_label(format!(
                                            "Make field {header} part of the primary key"
                                        ))
                                        .checked(row.key)
                                        .disabled(!row.include)
                                        .on_click(cx.listener(
                                            move |this, checked: &bool, _, cx| {
                                                if let Some(row) = this.new_rows.get_mut(index) {
                                                    row.key = *checked;
                                                }
                                                this.outcome = None;
                                                cx.notify();
                                            },
                                        )),
                                )
                                .child(
                                    div().flex_1().min_w_0().child(muted(sample, cx).truncate()),
                                ),
                        )
                        .when_some(problem, |this, message| {
                            this.child(error_line(message, cx.theme().danger))
                        })
                        .when(
                            row.include
                                && row.inferred.type_name != row.type_name.read(cx).value().trim(),
                            |this| {
                                this.child(muted(
                                    format!("Inferred from the sample: {}", row.inferred.type_name),
                                    cx,
                                ))
                            },
                        )
                });
                let sampled = self.sample.as_ref().map_or(0, |sample| sample.rows.len());
                v_flex()
                    .gap_2()
                    .child(muted(
                        format!(
                            "Types are inferred from the first {}; every one can be changed.",
                            rows(sampled as u64)
                        ),
                        cx,
                    ))
                    .children(new_rows)
                    .into_any_element()
            }
        }
    }

    fn render_preview(&self, plan: &TableImport, cx: &mut Context<Self>) -> impl IntoElement {
        let engine = self.connection.config.engine;
        let names: Vec<String> = plan
            .written()
            .map(|(column, _)| column.name.clone())
            .collect();
        let records = self
            .sample
            .as_ref()
            .map(|sample| sample.rows.iter().take(PREVIEW_ROWS).collect::<Vec<_>>())
            .unwrap_or_default();
        let header = h_flex().children(names.iter().map(|name| {
            div()
                .w(px(130.))
                .flex_shrink_0()
                .px_1()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .truncate()
                .child(name.clone())
        }));
        let body = records.into_iter().map(|record| {
            match plan.row(&record.fields, engine) {
                Ok(cells) => {
                    // Keyword constants are pasted, not bound, so they are
                    // put back in their place for the preview.
                    let mut bound = cells.into_iter();
                    h_flex()
                        .children(plan.written().map(|(_, source)| {
                            let value = match source {
                                Source::Constant(value)
                                    if crate::db::sql::keyword_literal(value).is_some() =>
                                {
                                    Some(value.clone())
                                }
                                _ => bound.next().flatten(),
                            };
                            cell(value, cx)
                        }))
                        .into_any_element()
                }
                Err(message) => error_line(
                    format!("line {}: {message}", record.line),
                    cx.theme().danger,
                )
                .into_any_element(),
            }
        });
        div()
            .id("csv-preview")
            .overflow_x_scroll()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .p_1()
            .child(v_flex().gap_1().child(header).children(body))
    }

    fn render_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let existing = self.mode == Mode::Existing;
        let policy = OnError::ALL
            .iter()
            .position(|policy| *policy == self.on_error)
            .unwrap_or(0);
        let conflict = OnConflict::ALL
            .iter()
            .position(|conflict| *conflict == self.on_conflict)
            .unwrap_or(0);
        let has_key = self.existing.iter().any(|row| row.column.primary_key);

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_6()
                    .items_start()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(muted("If a row fails", cx))
                            .child(
                                RadioGroup::new("csv-policy")
                                    .selected_index(Some(policy))
                                    .on_change(cx.listener(|this, index: &usize, _, cx| {
                                        if let Some(policy) = OnError::ALL.get(*index) {
                                            this.on_error = *policy;
                                            cx.notify();
                                        }
                                    }))
                                    .children(OnError::ALL.iter().enumerate().map(|(ix, policy)| {
                                        Radio::new(SharedString::from(format!("csv-policy-{ix}")))
                                            .label(match policy {
                                                OnError::Rollback => "Import nothing (roll back)",
                                                OnError::Stop => "Stop, keeping rows before it",
                                                OnError::Continue => "Skip it and list it",
                                            })
                                    })),
                            ),
                    )
                    .when(existing, |this| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .child(muted("If a row's key is already there", cx))
                                .child(
                                    RadioGroup::new("csv-conflict")
                                        .selected_index(Some(conflict))
                                        .on_change(cx.listener(|this, index: &usize, _, cx| {
                                            if let Some(conflict) = OnConflict::ALL.get(*index) {
                                                this.on_conflict = *conflict;
                                                this.outcome = None;
                                                cx.notify();
                                            }
                                        }))
                                        .children(OnConflict::ALL.iter().enumerate().map(
                                            |(ix, conflict)| {
                                                Radio::new(SharedString::from(format!(
                                                    "csv-conflict-{ix}"
                                                )))
                                                .label(conflict.label())
                                                // Updating needs a key to match on.
                                                .disabled(*conflict == OnConflict::Update && !has_key)
                                            },
                                        )),
                                ),
                        )
                    }),
            )
            .when(existing, |this| {
                this.child(
                    Checkbox::new("csv-empty-first")
                        .label("Delete the table's existing rows first")
                        .checked(self.empty_first)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.empty_first = *checked;
                            this.empty_confirmed = false;
                            this.outcome = None;
                            cx.notify();
                        })),
                )
                .when(self.empty_first, |this| {
                    this.child(
                        v_flex()
                            .pl_6()
                            .gap_1()
                            .child(div().text_xs().text_color(cx.theme().warning).child(
                                if self.on_error == OnError::Rollback
                                    && self.connection.config.engine == Engine::MySql
                                {
                                    "Warning: every row now in the table is deleted. If the import is rolled back, they come back — as long as the table's storage engine can roll back (InnoDB). A table that cannot is refused before anything is deleted."
                                } else if self.on_error == OnError::Rollback {
                                    "Warning: every row now in the table is deleted. If the import is rolled back, they come back."
                                } else {
                                    "Warning: every row now in the table is deleted, and stays deleted even if the import stops partway. Choose \"Import nothing\" to make it all-or-nothing."
                                },
                            ))
                            .child(
                                Checkbox::new("csv-empty-confirm")
                                    .label("I understand the existing rows are deleted")
                                    .checked(self.empty_confirmed)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.empty_confirmed = *checked;
                                        cx.notify();
                                    })),
                            ),
                    )
                })
            })
            .when(
                self.connection.config.engine == Engine::MySql && self.mode == Mode::New,
                |this| {
                    this.child(muted(
                        "MySQL commits CREATE TABLE on its own; if the import is rolled back, the new table is dropped again.",
                        cx,
                    ))
                },
            )
    }

    /// The findings of a run or a check: the summary line and the failed rows.
    fn render_outcome(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let outcome = self.outcome.as_ref()?;
        let theme = cx.theme();
        if let Some(failure) = &outcome.failure {
            return Some(error_line(failure.clone(), theme.danger).into_any_element());
        }
        let summary = outcome.summary.as_ref()?;
        let failures = summary.failures();
        let color = if summary.rolled_back || (failures > 0 && outcome.check) {
            theme.danger
        } else if failures > 0 || summary.stopped {
            theme.warning
        } else {
            theme.success
        };
        let line = if failures > 0 || summary.rolled_back {
            format!("Error: {}", summary.summary())
        } else {
            summary.summary()
        };
        Some(
            v_flex()
                .gap_2()
                .child(div().text_sm().text_color(color).child(line))
                .children(summary.notes.iter().map(|note| muted(note.clone(), cx)))
                .when(!summary.errors.is_empty(), |this| {
                    this.child(self.render_errors(summary, cx)).child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("csv-copy-errors")
                                    .ghost()
                                    .xsmall()
                                    .label("Copy errors")
                                    .on_click(cx.listener(|this, _, _, cx| this.copy_errors(cx))),
                            )
                            .child(
                                Button::new("csv-save-rejected")
                                    .ghost()
                                    .xsmall()
                                    .label(if summary.dropped_errors > 0 {
                                        format!(
                                            "Save the first {} failed rows as CSV…",
                                            summary.errors.len()
                                        )
                                    } else {
                                        "Save failed rows as CSV…".to_string()
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_rejected(window, cx)
                                    })),
                            ),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_errors(&self, summary: &TableSummary, cx: &Context<Self>) -> impl IntoElement {
        let rows = summary.errors.iter().take(200).map(|error| {
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(format!("Error at line {}: {}", error.line, error.message)),
                )
                .child(muted(error.fields.join(", "), cx).truncate())
        });
        div()
            .id("csv-errors")
            .max_h(px(180.))
            .overflow_y_scroll()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .p_2()
            .child(v_flex().gap_2().children(rows))
            .when(summary.errors.len() > 200, |this| {
                this.child(muted(
                    format!(
                        "…{} more in Copy errors and the saved file.",
                        summary.errors.len() - 200
                    ),
                    cx,
                ))
            })
    }

    fn render_ready(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let plan = self.plan(cx);
        let problems = plan
            .as_ref()
            .map(|plan| self.problems(plan))
            .unwrap_or_default();
        let blocked = self.blocked_reason(cx);
        let target = plan
            .as_ref()
            .map(|plan| plan.table.name.clone())
            .unwrap_or_default();
        let estimate = self
            .sample
            .as_ref()
            .map_or(0, |sample| sample.estimated_rows());
        let truncated = self.sample.as_ref().is_some_and(|sample| sample.truncated);
        let label = if self.mode == Mode::New {
            format!("Create {target} and import")
        } else if truncated {
            format!("Import about {} into {target}", rows(estimate))
        } else {
            format!("Import {} into {target}", rows(estimate))
        };
        let table_problems: Vec<String> = problems
            .iter()
            .filter(|problem| problem.column.is_none())
            .map(|problem| problem.message.clone())
            .collect();

        v_flex()
            .size_full()
            .gap_3()
            .child(
                div()
                    .id("csv-import-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_4()
                            .pr_2()
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(heading("FILE", cx))
                                    .child(self.render_file(cx)),
                            )
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(heading("INTO", cx))
                                    .child(self.render_target(cx)),
                            )
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(heading("COLUMNS", cx))
                                    .child(self.render_columns(plan.as_ref(), &problems, cx)),
                            )
                            .when_some(
                                plan.as_ref().filter(|plan| plan.written().next().is_some()),
                                |this, plan| {
                                    this.child(
                                        v_flex()
                                            .gap_2()
                                            .child(heading("PREVIEW", cx))
                                            .child(self.render_preview(plan, cx)),
                                    )
                                },
                            )
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(heading("OPTIONS", cx))
                                    .child(self.render_options(cx)),
                            )
                            .when_some(self.render_outcome(cx), |this, outcome| {
                                this.child(
                                    v_flex().gap_2().child(heading("CHECK", cx)).child(outcome),
                                )
                            }),
                    ),
            )
            .children(
                table_problems
                    .into_iter()
                    .map(|message| error_line(message, cx.theme().danger)),
            )
            .when_some(
                blocked
                    .clone()
                    .filter(|_| self.connection.config.safety.is_read_only()),
                |this, reason| {
                    this.child(error_line(
                        format!("Cannot import: {reason}"),
                        cx.theme().danger,
                    ))
                },
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("csv-close")
                            .ghost()
                            .small()
                            .label("Close")
                            .tooltip_with_action(
                                "Close the import dialog",
                                &CloseCsvImport,
                                Some("CsvImportDialog"),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .child(
                        Button::new("csv-check")
                            .outline()
                            .small()
                            .label(format!("Check first {}", rows(CHECK_ROWS as u64)))
                            .disabled(blocked.is_some())
                            .tooltip(SharedString::from(blocked.clone().unwrap_or_else(|| {
                                "Try the first rows inside a transaction that is always rolled back"
                                    .to_string()
                            })))
                            .on_click(cx.listener(|this, _, _, cx| this.start(true, cx))),
                    )
                    .child(
                        Button::new("csv-start")
                            .primary()
                            .small()
                            .label(label)
                            .disabled(blocked.is_some())
                            .when_some(blocked, |button, reason| {
                                button.tooltip(SharedString::from(reason))
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.start(false, cx))),
                    ),
            )
    }

    fn render_running(&mut self, check: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let elapsed = self.ticker.track(true, cx);
        let percent = self.progress.percent();
        let verb = if check { "Checking" } else { "Importing" };
        v_flex()
            .size_full()
            .gap_3()
            .child(div().text_sm().child(self.file_name.clone()))
            .child(
                Progress::new("csv-progress")
                    .small()
                    .value(percent)
                    .accessibility_label(SharedString::from(format!(
                        "Import progress: {percent:.0}%"
                    ))),
            )
            .child(muted(
                busy::with_elapsed(
                    &format!(
                        "{verb}… {percent:.0}% · {} read · {} failed · line {}",
                        rows(self.progress.rows),
                        rows(self.progress.errors),
                        self.progress.line
                    ),
                    elapsed,
                ),
                cx,
            ))
            .child(
                h_flex().gap_2().justify_end().child(
                    Button::new("csv-stop")
                        .outline()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                ),
            )
    }

    fn render_done(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .gap_3()
            .child(div().text_sm().child(self.file_name.clone()))
            .child(
                div()
                    .id("csv-done")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(self.render_outcome(cx)),
            )
            .child(
                h_flex().gap_2().justify_end().child(
                    Button::new("csv-done-close")
                        .primary()
                        .small()
                        .label("Close")
                        .tooltip_with_action(
                            "Close the import dialog",
                            &CloseCsvImport,
                            Some("CsvImportDialog"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                ),
            )
    }
}

/// A control with its label above it.
fn labelled(
    label: &'static str,
    control: impl IntoElement,
    width: f32,
    cx: &Context<CsvImportView>,
) -> impl IntoElement {
    v_flex()
        .gap_0p5()
        .w(px(width))
        .child(muted(label, cx))
        .child(control)
}

/// A file size, in units a person reads.
fn bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

impl Render for CsvImportView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.state {
            State::Ready => {
                self.ticker.track(false, cx);
                self.render_ready(cx).into_any_element()
            }
            State::Running { check } => self.render_running(check, cx).into_any_element(),
            State::Done => {
                self.ticker.track(false, cx);
                self.render_done(cx).into_any_element()
            }
        };
        v_flex()
            .id("csv-import-dialog")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .key_context("CsvImportDialog")
            .on_action(cx.listener(CsvImportView::on_close))
            .child(body)
    }
}
