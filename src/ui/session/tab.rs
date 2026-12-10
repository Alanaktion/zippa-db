//! What a session tab holds, and how the last run of it went.

use std::path::PathBuf;

use gpui_kit::Entity;

use crate::db::query::QueryResult;
use crate::db::result_label::ResultLabel;
use crate::db::{Engine, PinnedConnection, ScriptProgress, ScriptRun};
use crate::ui::busy::ElapsedTicker;
use crate::ui::plan_view::PlanView;
use crate::ui::query_editor::QueryEditor;
use crate::ui::result_edits::ResultEdits;
use crate::ui::schema_view::SchemaView;
use crate::ui::table_view::TableView;

use super::chart::ChartConfig;
use super::dashboard::DashboardView;
use super::limit::QueryLimit;
use super::tool::ToolView;

/// Whether a sidebar object is opened as its rows or its own definition.
///
/// A table's data tab and its structure tab are different tabs, so opening
/// either one has to know which of the two an already-open tab is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObjectViewMode {
    Data,
    Schema,
}

pub(crate) enum Status {
    Idle,
    Running,
    Done(String),
    Error(String),
}

impl Status {
    /// What the status bar says.
    ///
    /// An error names itself rather than relying on the colour it is drawn
    /// in, which is the only thing telling it apart from a summary otherwise.
    pub(crate) fn message(&self) -> String {
        match self {
            Status::Idle => "Ready".to_string(),
            Status::Running => "Running…".to_string(),
            Status::Done(summary) => summary.clone(),
            Status::Error(error) => format!("Error: {error}"),
        }
    }
}

/// What a tab holds: a query editor with its result, a table opened from
/// the sidebar, its structure, or one of the session's tools.
///
/// The query variant is the wide one — it carries the buffer, its results, and
/// the plan — and the others are a single entity handle. Boxing the query to
/// even them out would put an indirection on every accessor for no gain, since
/// a session holds a handful of these at once.
#[allow(clippy::large_enum_variant)]
pub(crate) enum TabContent {
    Query {
        editor: Entity<QueryEditor>,
        /// Draws the result grid, and writes the shown result back, when its rows map to a table's,
        /// and draws the grid with the line that says whether they do.
        edits: Entity<ResultEdits>,
        status: Status,
        /// The SQL file the buffer was read from or last written to.
        path: Option<PathBuf>,
        /// Every result the last run produced. A script that selects twice
        /// leaves two here, and the grid shows one of them at a time.
        results: Vec<QueryResult>,
        /// What each result's tab says, at the same index: built once when
        /// the results arrive, from the statement behind each.
        labels: Vec<ResultLabel>,
        /// The SQL behind each result, at the same index, when the run
        /// knows it: what decides whether that result can be edited.
        statements: Vec<Option<String>>,
        /// Which of them the grid is showing.
        result: usize,
        /// The error the result pane shows, from a run that failed outright.
        /// The pane is where a failure lives — attached to this tab, in the
        /// space the rows would have filled — rather than only crossing the
        /// status bar, where a long error is capped and scrolled and a tab
        /// left in the background says nothing until it is opened again.
        error: Option<String>,
        /// The engine the tab's connection speaks, for laying an export out.
        engine: Engine,
        /// Handle on the run in flight, so it can be given up on.
        running: Option<tokio::task::AbortHandle>,
        /// A script paused on a failure, waiting for the user's answer.
        script: Option<Box<ScriptRun>>,
        /// The connection this tab's runs go to, checked out on the first
        /// one and kept until the tab closes or the session changes
        /// database — so a transaction, `SET`, or `USE` lasts from one run to
        /// the next.
        pinned: Option<PinnedConnection>,
        /// The buffer's content as last opened or saved, to tell dirty from
        /// clean.
        baseline: String,
        /// The last plan this tab read, if any, so a plan can be looked at
        /// again after the grid has been.
        plan: Option<Entity<PlanView>>,
        /// Whether the pane is showing the plan rather than the result grid.
        show_plan: bool,
        /// Whether the pane is showing the chart rather than the result grid.
        show_chart: bool,
        /// Whether the pane is showing the shown result's messages rather
        /// than the result grid. Only set when that result has messages;
        /// the switch itself only appears then, so a tab without any never
        /// offers a pane with nothing in it.
        show_messages: bool,
        /// Which columns the chart draws, and which kind it is.
        chart: ChartConfig,
        /// The `LIMIT` a lone `SELECT` from this tab goes out with.
        limit: QueryLimit,
        /// Counts the run in flight, for the status bar's `Running… 12 s`.
        clock: ElapsedTicker,
        /// How far the script in flight has got, when the run is a script.
        progress: Option<ScriptProgress>,
    },
    Table {
        view: Entity<TableView>,
    },
    Schema {
        view: Entity<SchemaView>,
    },
    /// A dashboard tab: a named set of widgets, each running its own SQL.
    Dashboard {
        view: Entity<DashboardView>,
    },
    /// One of the session's tools — the console, a server view, and so on.
    Tool(ToolView),
}
