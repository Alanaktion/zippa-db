//! Which field of the file goes into which column, and the SQL that writes it.
//!
//! Pure: the dialog builds a [`TableImport`] from what the user picked, and
//! everything here — auto-mapping, the problems shown beside each column,
//! the `CREATE TABLE`, the batched `INSERT` — is decided without a database
//! or a window, so it is unit-tested directly.

use std::path::PathBuf;

use super::OnError;
use super::delimited::CsvOptions;
use super::infer::{self, ValueKind};
use crate::db::config::Engine;
use crate::db::query::Cell;
use crate::db::sql::{self, qualified_name, quote_identifier};

/// One column of the table being written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetColumn {
    pub name: String,
    /// As the catalog spells it, for the dialog (`character varying(40)`).
    pub type_name: String,
    /// What a bound value is cast to on Postgres: the type without its width,
    /// so a value too long for the column is refused rather than cut short.
    pub cast_type: String,
    pub kind: ValueKind,
    pub nullable: bool,
    /// The server fills it in when it is left out (a default, an identity,
    /// an auto-increment, SQLite's rowid).
    pub has_default: bool,
    /// Computed by the server, so it cannot be written at all.
    pub generated: bool,
    pub primary_key: bool,
}

impl TargetColumn {
    /// A column of a table the import is about to create.
    pub fn new_column(name: &str, type_name: &str, primary_key: bool) -> Self {
        Self {
            name: name.to_string(),
            type_name: type_name.to_string(),
            cast_type: cast_type(type_name),
            kind: infer::kind_of(type_name),
            nullable: !primary_key,
            has_default: false,
            generated: false,
            primary_key,
        }
    }

    /// Whether leaving it out of the import fails every row.
    pub fn required(&self) -> bool {
        !self.nullable && !self.has_default && !self.generated
    }
}

/// Where a column's value comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A field of the file, by position.
    Field(usize),
    /// Left out of the `INSERT`, so the server's default (or `NULL`) applies.
    Skip,
    /// The same value on every row. `now()` and friends are pasted as the
    /// call, the way the grid accepts them; anything else is bound as text.
    Constant(String),
}

/// What an empty field means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmptyFields {
    /// `NULL`, except an empty string in a text column.
    #[default]
    NullExceptText,
    Null,
    /// An empty string everywhere (which a number column will refuse).
    EmptyText,
}

impl EmptyFields {
    pub const ALL: [EmptyFields; 3] = [
        EmptyFields::NullExceptText,
        EmptyFields::Null,
        EmptyFields::EmptyText,
    ];

    pub fn label(self) -> &'static str {
        match self {
            EmptyFields::NullExceptText => "NULL, but empty text in text columns",
            EmptyFields::Null => "NULL",
            EmptyFields::EmptyText => "Empty text",
        }
    }
}

/// How a field becomes a value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ValueOptions {
    pub empty: EmptyFields,
    /// A field reading exactly this is `NULL` (`\N`, `NULL`). Empty for none.
    pub null_marker: String,
    /// Trim spaces around every field.
    pub trim: bool,
}

impl ValueOptions {
    /// `field` as it is bound for `column`.
    pub fn convert(&self, field: &str, column: &TargetColumn, engine: Engine) -> Cell {
        let field = if self.trim { field.trim() } else { field };
        if !self.null_marker.is_empty() && field == self.null_marker {
            return None;
        }
        if field.is_empty() {
            return match self.empty {
                EmptyFields::Null => None,
                EmptyFields::EmptyText => Some(String::new()),
                EmptyFields::NullExceptText if column.kind.is_textual() => Some(String::new()),
                EmptyFields::NullExceptText => None,
            };
        }
        // MySQL takes no `Z` in a `DATETIME`, and no offset at all before
        // 8.0.19 or on MariaDB: the moment goes in as UTC, the zone sqlx
        // sets on every MySQL session, which is what a server that reads
        // the offset would store too.
        if engine == Engine::MySql
            && matches!(column.kind, ValueKind::Timestamp | ValueKind::TimestampTz)
            && infer::is_timestamp(field) == Some(true)
            && let Ok(moment) = field.parse::<jiff::Timestamp>()
        {
            return Some(moment.strftime("%Y-%m-%d %H:%M:%S%.f").to_string());
        }
        if column.kind == ValueKind::Boolean
            && let Some(value) = infer::boolean(field)
        {
            let text = match (engine, value) {
                (Engine::Postgres, true) => "true",
                (Engine::Postgres, false) => "false",
                (_, true) => "1",
                (_, false) => "0",
            };
            return Some(text.to_string());
        }
        Some(field.to_string())
    }
}

/// Why `value` cannot go into a new MySQL `DECIMAL` column without being
/// rounded, if it cannot. MySQL rounds a value with more digits after the
/// point than the column keeps and raises only a note, even in strict mode;
/// a new table's scale comes from a sample of the file, so a later value
/// that does not fit is refused rather than quietly changed.
fn rounded_away(value: Option<&str>, column: &TargetColumn, engine: Engine) -> Option<String> {
    if engine != Engine::MySql || column.kind != ValueKind::Decimal {
        return None;
    }
    let value = value?;
    let fraction = value
        .trim()
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len());
    let scale = decimal_scale(&column.type_name)?;
    (fraction > scale).then(|| {
        format!(
            "{value} has {fraction} digit{} after the point, and column {} ({}) keeps {scale}, \
             so MySQL would round it; widen the column's type",
            if fraction == 1 { "" } else { "s" },
            column.name,
            column.type_name
        )
    })
}

/// How many digits after the point a MySQL `DECIMAL(p,s)` keeps: `s`, or
/// none for `DECIMAL(p)` and a bare `DECIMAL`.
fn decimal_scale(type_name: &str) -> Option<usize> {
    let lower = type_name.trim().to_ascii_lowercase();
    let (head, rest) = lower.split_once('(').unwrap_or((lower.as_str(), ""));
    if !matches!(head.trim(), "decimal" | "numeric" | "dec" | "fixed") {
        return None;
    }
    let inside = rest.split_once(')').map_or("", |(inside, _)| inside);
    match inside.split_once(',') {
        Some((_, scale)) => scale.trim().parse().ok(),
        None => Some(0),
    }
}

/// What happens when a row's key is already in the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnConflict {
    /// The row fails like any other error.
    #[default]
    Fail,
    /// The row is left out, and counted as skipped.
    Skip,
    /// The existing row's mapped columns are overwritten.
    Update,
}

impl OnConflict {
    pub const ALL: [OnConflict; 3] = [OnConflict::Fail, OnConflict::Skip, OnConflict::Update];

    pub fn label(self) -> &'static str {
        match self {
            OnConflict::Fail => "Treat as an error",
            OnConflict::Skip => "Skip the row",
            OnConflict::Update => "Update the existing row",
        }
    }
}

/// The table an import writes into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetTable {
    pub schema: Option<String>,
    pub name: String,
    /// Created by the import, as part of the run.
    pub create: bool,
}

impl TargetTable {
    pub fn qualified(&self, engine: Engine) -> String {
        qualified_name(self.schema.as_deref(), &self.name, engine)
    }
}

/// Everything a run needs.
#[derive(Debug, Clone)]
pub struct TableImport {
    pub path: PathBuf,
    pub csv: CsvOptions,
    pub values: ValueOptions,
    pub table: TargetTable,
    /// Every column of the table, each with where its value comes from.
    pub columns: Vec<(TargetColumn, Source)>,
    pub on_error: OnError,
    pub on_conflict: OnConflict,
    /// Delete the table's rows first, inside the run.
    pub empty_first: bool,
}

impl TableImport {
    /// The columns the `INSERT` names, in order: every one not skipped.
    pub fn written(&self) -> impl Iterator<Item = &(TargetColumn, Source)> {
        self.columns
            .iter()
            .filter(|(_, source)| *source != Source::Skip)
    }

    /// A record's values for [`Self::written`], or why it cannot be written.
    pub fn row(&self, fields: &[String], engine: Engine) -> Result<Vec<Cell>, String> {
        let mut cells = Vec::new();
        for (column, source) in self.written() {
            match source {
                Source::Field(index) => match fields.get(*index) {
                    Some(field) => {
                        let cell = self.values.convert(field, column, engine);
                        if self.table.create
                            && let Some(message) = rounded_away(cell.as_deref(), column, engine)
                        {
                            return Err(message);
                        }
                        cells.push(cell);
                    }
                    None => {
                        return Err(format!(
                            "the row has {} field{}, but column {} reads field {}",
                            fields.len(),
                            if fields.len() == 1 { "" } else { "s" },
                            column.name,
                            index + 1
                        ));
                    }
                },
                Source::Constant(value) if sql::keyword_literal(value).is_some() => {}
                Source::Constant(value) => cells.push(Some(value.clone())),
                Source::Skip => {}
            }
        }
        Ok(cells)
    }

    /// How many values one row binds.
    pub fn bound_per_row(&self) -> usize {
        self.written()
            .filter(|(_, source)| match source {
                Source::Constant(value) => sql::keyword_literal(value).is_none(),
                _ => true,
            })
            .count()
    }

    /// How many rows one `INSERT` carries: as many as the engine's bind
    /// limit allows, and never more than 500.
    pub fn rows_per_batch(&self, engine: Engine) -> usize {
        let limit = match engine {
            Engine::Postgres | Engine::MySql => 65_535,
            Engine::Sqlite => 32_766,
        };
        (limit / self.bound_per_row().max(1)).clamp(1, 500)
    }

    /// The most field bytes one MySQL `INSERT` carries, well under the
    /// smallest `max_allowed_packet` a server is likely to have (1 MiB on an
    /// old MariaDB, 4 MiB on MySQL 5.7): a statement past it makes the
    /// server drop the connection rather than fail the statement, so the
    /// row-at-a-time retry would never get to run.
    pub fn batch_bytes(&self, engine: Engine) -> Option<usize> {
        (engine == Engine::MySql).then_some(768 * 1024)
    }

    /// The `CREATE TABLE` for a new table.
    pub fn create_sql(&self, engine: Engine) -> String {
        let mut parts: Vec<String> = self
            .columns
            .iter()
            .map(|(column, _)| {
                let mut part = format!(
                    "{} {}",
                    quote_identifier(&column.name, engine),
                    column.type_name
                );
                if !column.nullable {
                    part.push_str(" NOT NULL");
                }
                part
            })
            .collect();
        let keys: Vec<String> = self
            .columns
            .iter()
            .filter(|(column, _)| column.primary_key)
            .map(|(column, _)| column.name.clone())
            .collect();
        if !keys.is_empty() {
            parts.push(format!("PRIMARY KEY ({})", sql::quoted_list(&keys, engine)));
        }
        format!(
            "CREATE TABLE {} ({})",
            self.table.qualified(engine),
            parts.join(", ")
        )
    }

    /// One `INSERT` for `rows` rows, with the conflict clause asked for.
    pub fn insert_sql(&self, engine: Engine, rows: usize) -> String {
        let written: Vec<&(TargetColumn, Source)> = self.written().collect();
        let names: Vec<String> = written
            .iter()
            .map(|(column, _)| column.name.clone())
            .collect();
        let mut index = 0;
        let tuples: Vec<String> = (0..rows)
            .map(|_| {
                let values: Vec<String> = written
                    .iter()
                    .map(|(column, source)| match source {
                        Source::Constant(value) if sql::keyword_literal(value).is_some() => {
                            sql::keyword_literal(value).unwrap_or_default().to_string()
                        }
                        _ => {
                            index += 1;
                            sql::typed_placeholder(engine, index, &placeholder_type(engine, column))
                        }
                    })
                    .collect();
                format!("({})", values.join(", "))
            })
            .collect();

        let verb = "INSERT INTO";
        let mut statement = format!(
            "{verb} {} ({}) VALUES {}",
            self.table.qualified(engine),
            sql::quoted_list(&names, engine),
            tuples.join(", ")
        );
        statement.push_str(&self.conflict_clause(engine));
        statement
    }

    fn conflict_clause(&self, engine: Engine) -> String {
        let keys: Vec<String> = self
            .columns
            .iter()
            .filter(|(column, _)| column.primary_key)
            .map(|(column, _)| column.name.clone())
            .collect();
        let updated: Vec<String> = self
            .written()
            .filter(|(column, _)| !column.primary_key)
            .map(|(column, _)| quote_identifier(&column.name, engine))
            .collect();
        match (self.on_conflict, engine) {
            (OnConflict::Fail, _) => String::new(),
            (OnConflict::Skip, Engine::Postgres | Engine::Sqlite) => {
                " ON CONFLICT DO NOTHING".to_string()
            }
            (OnConflict::Update, Engine::Postgres | Engine::Sqlite) => {
                let target = sql::quoted_list(&keys, engine);
                if updated.is_empty() {
                    return format!(" ON CONFLICT ({target}) DO NOTHING");
                }
                let sets: Vec<String> = updated
                    .iter()
                    .map(|name| format!("{name} = excluded.{name}"))
                    .collect();
                format!(" ON CONFLICT ({target}) DO UPDATE SET {}", sets.join(", "))
            }
            // `INSERT IGNORE` would also turn a bad value into a warning and
            // a stored zero, so a duplicate is skipped by "updating" a key
            // column to itself instead, which changes nothing.
            (OnConflict::Skip, Engine::MySql) => {
                let column = keys
                    .first()
                    .cloned()
                    .or_else(|| self.written().next().map(|(column, _)| column.name.clone()))
                    .unwrap_or_default();
                let column = quote_identifier(&column, engine);
                format!(" ON DUPLICATE KEY UPDATE {column} = {column}")
            }
            (OnConflict::Update, Engine::MySql) => {
                if updated.is_empty() {
                    let column = quote_identifier(keys.first().map_or("", String::as_str), engine);
                    return format!(" ON DUPLICATE KEY UPDATE {column} = {column}");
                }
                let sets: Vec<String> = updated
                    .iter()
                    .map(|name| format!("{name} = VALUES({name})"))
                    .collect();
                format!(" ON DUPLICATE KEY UPDATE {}", sets.join(", "))
            }
        }
    }

    /// The statement that empties the table first: a `DELETE` on every
    /// engine. MySQL's `TRUNCATE` commits on its own, SQLite has none, and
    /// Postgres refuses one on a table another table's foreign key names
    /// (even an empty one) and asks for a privilege of its own.
    pub fn empty_sql(&self, engine: Engine) -> String {
        format!("DELETE FROM {}", self.table.qualified(engine))
    }

    /// Everything that stops the import from starting, in words, each with
    /// the column it is about when there is one.
    pub fn problems(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        if self.table.name.trim().is_empty() {
            problems.push(Problem::table("the table needs a name"));
        }
        if self.written().next().is_none() {
            problems.push(Problem::table("no column reads anything from the file"));
        }
        for (index, (column, source)) in self.columns.iter().enumerate() {
            let problem = match source {
                _ if self.table.create && column.name.trim().is_empty() => {
                    Some("the column needs a name".to_string())
                }
                _ if self.table.create && column.type_name.trim().is_empty() => {
                    Some("the column needs a type".to_string())
                }
                Source::Skip if column.required() => {
                    Some("this column needs a value: it is NOT NULL with no default".to_string())
                }
                Source::Field(_) | Source::Constant(_) if column.generated => {
                    Some("the server computes this column, so it cannot be written".to_string())
                }
                Source::Field(_) | Source::Constant(_) if column.kind == ValueKind::Binary => {
                    Some("binary columns cannot be read from a CSV field".to_string())
                }
                _ => None,
            };
            if let Some(message) = problem {
                problems.push(Problem {
                    column: Some(index),
                    message,
                });
            }
        }
        if self.table.create {
            let mut seen = std::collections::HashSet::new();
            for (index, (column, _)) in self.columns.iter().enumerate() {
                if !seen.insert(column.name.trim().to_ascii_lowercase()) {
                    problems.push(Problem {
                        column: Some(index),
                        message: format!("another column is already named {}", column.name),
                    });
                }
            }
        }
        if self.on_conflict == OnConflict::Update {
            let keys: Vec<&TargetColumn> = self
                .columns
                .iter()
                .filter(|(column, _)| column.primary_key)
                .map(|(column, _)| column)
                .collect();
            if keys.is_empty() {
                problems.push(Problem::table(
                    "updating existing rows needs a primary key on the table",
                ));
            } else if self
                .columns
                .iter()
                .any(|(column, source)| column.primary_key && *source == Source::Skip)
            {
                problems.push(Problem::table(
                    "updating existing rows needs every primary key column mapped",
                ));
            }
        }
        problems
    }
}

/// One thing in the way of an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The column's index in [`TableImport::columns`], or `None` for the
    /// table as a whole.
    pub column: Option<usize>,
    pub message: String,
}

impl Problem {
    fn table(message: &str) -> Self {
        Self {
            column: None,
            message: message.to_string(),
        }
    }
}

/// The type a column's placeholder is cast to.
fn placeholder_type(engine: Engine, column: &TargetColumn) -> String {
    match engine {
        Engine::Postgres => column.cast_type.clone(),
        // MySQL's placeholder only cares about a `BIT` column.
        Engine::MySql if column.type_name.to_ascii_lowercase().starts_with("bit") => {
            "BIT".to_string()
        }
        _ => String::new(),
    }
}

/// `type_name` without its width, and a width-free type where dropping the
/// width would change it (`character` alone is `character(1)`).
pub fn cast_type(type_name: &str) -> String {
    let trimmed = type_name.trim();
    let array = trimmed.ends_with("[]");
    let base = trimmed.trim_end_matches("[]");
    let base = match base.split_once('(') {
        Some((head, rest)) => {
            // `timestamp(3) with time zone`: keep what follows the width.
            let tail = rest.split_once(')').map_or("", |(_, tail)| tail);
            format!("{}{}", head.trim_end(), tail)
        }
        None => base.to_string(),
    };
    let base = match base.to_ascii_lowercase().as_str() {
        "character" | "char" | "bpchar" => "text".to_string(),
        "bit" => "varbit".to_string(),
        _ => base,
    };
    if array { format!("{base}[]") } else { base }
}

/// A name brought to a comparable form: lower case, with `_`, `-`, spaces,
/// and dots dropped.
fn normalized(name: &str) -> String {
    name.chars()
        .filter(|character| !matches!(character, '_' | '-' | ' ' | '.'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// For each column, the header it should read: an exact name first, then
/// the same name up to case and separators. A file without a header maps
/// by position instead. A header is used once at most.
pub fn auto_map(columns: &[TargetColumn], headers: &[String], has_header: bool) -> Vec<Source> {
    if !has_header {
        // Generated and defaulted keys (an `id serial`) are skipped over, so
        // a bare file of data lines up with the columns that need it.
        let mut next = 0;
        return columns
            .iter()
            .map(|column| {
                if column.generated
                    || (column.primary_key && column.has_default)
                    || next >= headers.len()
                {
                    Source::Skip
                } else {
                    next += 1;
                    Source::Field(next - 1)
                }
            })
            .collect();
    }

    let mut used = vec![false; headers.len()];
    let mut sources = vec![Source::Skip; columns.len()];
    fn exact(column: &str, header: &str) -> bool {
        column == header.trim()
    }
    fn loose(column: &str, header: &str) -> bool {
        normalized(column) == normalized(header)
    }
    let passes: [fn(&str, &str) -> bool; 2] = [exact, loose];
    for matches in passes {
        for (column_index, column) in columns.iter().enumerate() {
            if sources[column_index] != Source::Skip || column.generated {
                continue;
            }
            if let Some(header) = (0..headers.len())
                .find(|header| !used[*header] && matches(&column.name, &headers[*header]))
            {
                used[header] = true;
                sources[column_index] = Source::Field(header);
            }
        }
    }
    sources
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, type_name: &str) -> TargetColumn {
        TargetColumn::new_column(name, type_name, false)
    }

    fn import(columns: Vec<(TargetColumn, Source)>) -> TableImport {
        TableImport {
            path: PathBuf::from("x.csv"),
            csv: CsvOptions::default(),
            values: ValueOptions::default(),
            table: TargetTable {
                schema: None,
                name: "people".into(),
                create: false,
            },
            columns,
            on_error: OnError::Rollback,
            on_conflict: OnConflict::Fail,
            empty_first: false,
        }
    }

    #[test]
    fn headers_map_by_name_then_loosely() {
        let columns = vec![
            column("id", "integer"),
            column("first_name", "text"),
            column("Email", "text"),
            column("missing", "text"),
        ];
        let headers = ["E-mail", "First Name", "id"].map(str::to_string);
        assert_eq!(
            auto_map(&columns, &headers, true),
            [
                Source::Field(2),
                Source::Field(1),
                Source::Field(0),
                Source::Skip
            ]
        );
    }

    #[test]
    fn a_headerless_file_maps_by_position_past_a_generated_key() {
        let mut id = column("id", "integer");
        id.primary_key = true;
        id.has_default = true;
        let columns = vec![id, column("name", "text"), column("age", "integer")];
        let headers = ["column_1", "column_2"].map(str::to_string);
        assert_eq!(
            auto_map(&columns, &headers, false),
            [Source::Skip, Source::Field(0), Source::Field(1)]
        );
    }

    #[test]
    fn empty_fields_follow_the_column_kind() {
        let options = ValueOptions::default();
        let text = column("name", "text");
        let number = column("age", "integer");
        assert_eq!(
            options.convert("", &text, Engine::Postgres),
            Some(String::new())
        );
        assert_eq!(options.convert("", &number, Engine::Postgres), None);

        let marked = ValueOptions {
            null_marker: "\\N".into(),
            trim: true,
            ..ValueOptions::default()
        };
        assert_eq!(marked.convert("\\N", &text, Engine::Postgres), None);
        assert_eq!(
            marked.convert(" Ann ", &text, Engine::Postgres),
            Some("Ann".into())
        );
        // A cell reading NULL is the four letters, unless it is the marker.
        assert_eq!(
            options.convert("NULL", &text, Engine::Postgres),
            Some("NULL".into())
        );
    }

    #[test]
    fn booleans_are_spelled_for_the_engine() {
        let options = ValueOptions::default();
        let flag = column("active", "boolean");
        assert_eq!(
            options.convert("Yes", &flag, Engine::Postgres),
            Some("true".into())
        );
        assert_eq!(
            options.convert("no", &flag, Engine::MySql),
            Some("0".into())
        );
        assert_eq!(
            options.convert("maybe", &flag, Engine::Sqlite),
            Some("maybe".into())
        );
    }

    #[test]
    fn the_insert_binds_fields_and_pastes_keyword_constants() {
        let plan = import(vec![
            (column("id", "integer"), Source::Field(0)),
            (column("name", "character varying(20)"), Source::Field(1)),
            (column("note", "text"), Source::Skip),
            (
                column("added", "timestamp"),
                Source::Constant("now()".into()),
            ),
            (column("source", "text"), Source::Constant("now".into())),
        ]);
        assert_eq!(
            plan.insert_sql(Engine::Postgres, 2),
            "INSERT INTO people (id, name, added, source) VALUES \
             (cast($1 as integer), cast($2 as character varying), NOW(), cast($3 as text)), \
             (cast($4 as integer), cast($5 as character varying), NOW(), cast($6 as text))"
        );
        assert_eq!(
            plan.insert_sql(Engine::Sqlite, 1),
            "INSERT INTO people (id, name, added, source) VALUES (?, ?, NOW(), ?)"
        );
        assert_eq!(plan.bound_per_row(), 3);
        assert_eq!(
            plan.row(&["1".into(), "Ann".into()], Engine::Sqlite),
            Ok(vec![
                Some("1".into()),
                Some("Ann".into()),
                Some("now".into())
            ])
        );
        assert!(plan.row(&["1".into()], Engine::Sqlite).is_err());
    }

    #[test]
    fn conflicts_are_handled_per_engine() {
        let mut id = column("id", "integer");
        id.primary_key = true;
        let mut plan = import(vec![
            (id, Source::Field(0)),
            (column("name", "text"), Source::Field(1)),
        ]);
        plan.on_conflict = OnConflict::Update;
        assert!(
            plan.insert_sql(Engine::Postgres, 1)
                .ends_with(" ON CONFLICT (id) DO UPDATE SET name = excluded.name")
        );
        assert!(
            plan.insert_sql(Engine::MySql, 1)
                .ends_with(" ON DUPLICATE KEY UPDATE name = VALUES(name)")
        );
        plan.on_conflict = OnConflict::Skip;
        assert!(
            plan.insert_sql(Engine::Sqlite, 1)
                .ends_with(" ON CONFLICT DO NOTHING")
        );
        assert!(
            plan.insert_sql(Engine::MySql, 1)
                .ends_with(" ON DUPLICATE KEY UPDATE id = id")
        );
    }

    #[test]
    fn problems_name_the_column() {
        let mut required = column("name", "text");
        required.nullable = false;
        let mut generated = column("total", "integer");
        generated.generated = true;
        let plan = import(vec![
            (required, Source::Skip),
            (generated, Source::Field(0)),
            (column("data", "bytea"), Source::Field(1)),
        ]);
        let problems = plan.problems();
        let columns: Vec<Option<usize>> = problems.iter().map(|problem| problem.column).collect();
        assert_eq!(columns, [Some(0), Some(1), Some(2)]);

        let mut update = import(vec![(column("name", "text"), Source::Field(0))]);
        update.on_conflict = OnConflict::Update;
        assert_eq!(update.problems().len(), 1);
    }

    #[test]
    fn a_new_table_is_created_with_its_key() {
        let mut plan = import(vec![
            (
                TargetColumn::new_column("id", "integer", true),
                Source::Field(0),
            ),
            (column("name", "text"), Source::Field(1)),
        ]);
        plan.table.create = true;
        assert_eq!(
            plan.create_sql(Engine::Postgres),
            "CREATE TABLE people (id integer NOT NULL, name text, PRIMARY KEY (id))"
        );
        plan.columns[1].0.name = "ID".into();
        assert_eq!(plan.problems().len(), 1);
    }

    #[test]
    fn a_cast_drops_the_width_but_keeps_the_type() {
        assert_eq!(cast_type("character varying(255)"), "character varying");
        assert_eq!(cast_type("character(3)"), "text");
        assert_eq!(cast_type("numeric(10,2)"), "numeric");
        assert_eq!(
            cast_type("timestamp(3) with time zone"),
            "timestamp with time zone"
        );
        assert_eq!(cast_type("integer[]"), "integer[]");
        assert_eq!(cast_type("bit(8)"), "varbit");
    }

    #[test]
    fn a_mysql_timestamp_with_an_offset_goes_in_as_utc() {
        let options = ValueOptions::default();
        let when = column("at", "DATETIME");
        assert_eq!(
            options.convert("2024-01-02T03:04:05Z", &when, Engine::MySql),
            Some("2024-01-02 03:04:05".into())
        );
        assert_eq!(
            options.convert("2024-01-02 03:04:05.25+02:00", &when, Engine::MySql),
            Some("2024-01-02 01:04:05.25".into())
        );
        // Without an offset it is a wall-clock time, left as written; and
        // Postgres reads the offset itself.
        assert_eq!(
            options.convert("2024-01-02 03:04:05", &when, Engine::MySql),
            Some("2024-01-02 03:04:05".into())
        );
        let stamp = column("at", "timestamptz");
        assert_eq!(
            options.convert("2024-01-02T03:04:05Z", &stamp, Engine::Postgres),
            Some("2024-01-02T03:04:05Z".into())
        );
    }

    #[test]
    fn a_new_mysql_decimal_refuses_a_value_it_would_round() {
        let mut plan = import(vec![(column("price", "DECIMAL(10,2)"), Source::Field(0))]);
        plan.table.create = true;
        let row = |value: &str| plan.row(&[value.to_string()], Engine::MySql);
        assert_eq!(row("19.99"), Ok(vec![Some("19.99".into())]));
        assert_eq!(row("7"), Ok(vec![Some("7".into())]));
        let refused = row("0.125").expect_err("rounded");
        assert!(refused.contains("keeps 2"), "{refused}");
        // Postgres keeps every digit of a numeric, so it never refuses.
        assert!(plan.row(&["0.125".into()], Engine::Postgres).is_ok());
        assert_eq!(decimal_scale("decimal(12)"), Some(0));
        assert_eq!(decimal_scale("DECIMAL"), Some(0));
        assert_eq!(decimal_scale("double"), None);
    }

    #[test]
    fn emptying_first_deletes_on_every_engine() {
        let plan = import(vec![(column("id", "integer"), Source::Field(0))]);
        for engine in [Engine::Postgres, Engine::MySql, Engine::Sqlite] {
            assert!(plan.empty_sql(engine).starts_with("DELETE FROM "));
        }
    }

    #[test]
    fn batches_stay_under_the_bind_limit() {
        let columns = (0..100)
            .map(|n| (column(&format!("c{n}"), "text"), Source::Field(n)))
            .collect();
        let plan = import(columns);
        assert_eq!(plan.rows_per_batch(Engine::Sqlite), 327);
        assert_eq!(plan.rows_per_batch(Engine::Postgres), 500);
        // MySQL also caps a statement's bytes; the others need not.
        assert!(plan.batch_bytes(Engine::MySql).is_some());
        assert_eq!(plan.batch_bytes(Engine::Postgres), None);
    }
}
