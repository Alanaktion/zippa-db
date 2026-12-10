//! Opening the Import CSV dialog over the session, and what its run changes.

use std::path::PathBuf;

use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity, Window, px};

use super::{ImportCsv, Session};
use crate::db::DatabaseObject;
use crate::ui::csv_import::{CsvImportEvent, CsvImportView};
use crate::ui::sql_file;

impl Session {
    /// `Cmd`/`Ctrl`+`Alt`+`I` and the menus: aimed at the table in the
    /// active tab, if it is showing one.
    pub(super) fn on_import_csv(
        &mut self,
        _: &ImportCsv,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .active_panel()
            .and_then(|panel| panel.read(cx).object(cx))
            .filter(|object| object.kind == crate::db::ObjectKind::Table);
        self.import_csv(target, window, cx);
    }

    /// Ask for a CSV file, then open the dialog aimed at `target`, or at a
    /// new table when there is none.
    pub(crate) fn import_csv(
        &mut self,
        target: Option<DatabaseObject>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.csv_import.is_some() {
            return;
        }
        let prompt = sql_file::prompt_for_import(cx);
        cx.spawn(async move |this, cx| match prompt.await {
            Ok(Some(path)) => {
                this.update_in(cx, |this, window, cx| {
                    this.open_csv_import(path, target, window, cx)
                })
                .ok();
            }
            Ok(None) => {}
            Err(error) => {
                this.update_in(cx, |this, window, cx| this.report(error, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Build the dialog for `path`, if one is not already open.
    pub(crate) fn open_csv_import(
        &mut self,
        path: PathBuf,
        target: Option<DatabaseObject>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.csv_import.is_some() {
            return;
        }
        let connection = self.connection.clone();
        let objects = self.objects().to_vec();
        let view = cx.new(|cx| CsvImportView::new(connection, path, &objects, target, window, cx));
        cx.subscribe_in(&view, window, Self::on_csv_import_event)
            .detach();

        let session = cx.entity().downgrade();
        let body = view.clone();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let session = session.clone();
            dialog
                .title("Import CSV")
                .w(px(900.))
                .h(px(700.))
                // `enter` must not dismiss it; `escape` is bound to
                // `CloseCsvImport` on the body instead.
                .keyboard(false)
                // Closed from outside its body: a run still going is stopped
                // rather than left with nothing on screen to stop it.
                .on_close(move |_, _window, cx| {
                    session
                        .update(cx, |this, cx| {
                            if let Some(view) = this.csv_import.take() {
                                view.update(cx, |view, cx| view.cancel(cx));
                            }
                            cx.notify();
                        })
                        .ok();
                })
                .child(body.clone())
        });

        view.update(cx, |view, cx| view.focus(window, cx));
        self.csv_import = Some(view);
    }

    fn on_csv_import_event(
        &mut self,
        _: &Entity<CsvImportView>,
        event: &CsvImportEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            CsvImportEvent::Dismissed => {
                self.csv_import = None;
                window.close_dialog(cx);
                cx.notify();
            }
            CsvImportEvent::Finished(object) => {
                // A new table joins the sidebar, and an open tab on the
                // table is stale (its refresh asks before dropping staged
                // edits).
                self.reload_metadata(cx);
                if let Some(view) = self.table_view_of(object, cx) {
                    view.update(cx, |view, cx| view.refresh(cx));
                }
            }
        }
    }

    /// Stop a CSV import in flight, the way [`Self::cancel_import`] does a
    /// dump import.
    pub(crate) fn cancel_csv_import(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.csv_import.clone() {
            view.update(cx, |view, cx| view.cancel(cx));
        }
    }
}
