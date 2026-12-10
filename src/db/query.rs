//! Result sets returned by a query.

use std::time::Duration;

/// A single cell. `None` is SQL `NULL`, which the grid renders differently from
/// an empty string.
pub type Cell = Option<String>;

/// One notice, warning, or note the server reported for a statement — the
/// things that are neither rows nor an error, so a run used to drop them.
/// `level` is the server's own word (`Warning`, `Note`, …) and `code` its
/// number, when it gives one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryMessage {
    pub level: String,
    pub code: Option<String>,
    pub text: String,
}

impl QueryMessage {
    /// `"Warning 1265: Data truncated for column 'x'"`, or `"Note: …"`
    /// when the server gave no number.
    pub fn display(&self) -> String {
        match &self.code {
            Some(code) => format!("{} {code}: {}", self.level, self.text),
            None => format!("{}: {}", self.level, self.text),
        }
    }
}

/// Where one result column's values came from, as the driver reports it.
///
/// What lets a query result be written back: a column read straight from a
/// table names that table and its own column there, whatever the `AS` alias
/// the statement gave it. Anything else — an expression, an aggregate, a
/// column the driver could not trace — is [`ColumnSource::Expression`] or
/// [`ColumnSource::Unknown`] and is never written to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ColumnSource {
    /// The driver gave no answer.
    #[default]
    Unknown,
    /// Computed, or otherwise not one table's column.
    Expression,
    /// A table's own column. `schema` is the database (MySQL), the
    /// attached database (SQLite), or the schema (Postgres, once resolved),
    /// as the driver spells it; `None` when it named none.
    Table {
        schema: Option<String>,
        table: String,
        column: String,
    },
    /// Postgres names a column's table by catalog numbers only — the
    /// relation's oid and the column's attribute number — which
    /// [`crate::db::Connection::edit_target`] looks up.
    Relation { oid: u32, attnum: i16 },
}

/// The outcome of running one statement.
#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    pub columns: Vec<String>,
    /// Driver type name per column, e.g. `INT4`, `TEXT`, `BLOB`. Kept so
    /// generated writes can cast their parameters, and so the grid knows which
    /// cells hold values it could not read back.
    pub column_types: Vec<String>,
    /// Where each column came from, at the same index, when the driver
    /// said; empty for a result built by hand (a server tool's, a script's
    /// failure list), which is never written back.
    pub sources: Vec<ColumnSource>,
    pub rows: Vec<Vec<Cell>>,
    pub elapsed: Duration,
    /// Rows the statement changed, when the server said. A `select` reports
    /// nothing here; an `insert` or an `update` reports what it wrote.
    pub affected: Option<u64>,
    /// Notices and warnings the statement produced, in the order the server
    /// reported them. Empty unless the engine reports them on the
    /// connection the statement ran on: MySQL, read back with
    /// `SHOW WARNINGS` on the query tab's pinned connection. A pool read
    /// cannot carry them — the next statement on another connection would
    /// answer for a different session — and Postgres cannot carry them at
    /// all with this stack: sqlx 0.9 decodes a `NoticeResponse` only to
    /// log it (`sqlx-postgres`'s stream handler) and drops it, with no
    /// API to capture one per query, so a Postgres run's messages stay
    /// empty rather than being guessed at.
    pub messages: Vec<QueryMessage>,
    /// Which of a query tab's sessions read it (each checkout of the tab's
    /// connection is numbered), so its staged edits are written on that session or not at all; `0` for a result
    /// not read on a tab's connection.
    pub session: u64,
}

impl QueryResult {
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// `"12 rows in 4 ms"`, for the status bar.
    pub fn summary(&self) -> String {
        let milliseconds = self.elapsed.as_millis();

        // A statement that returned rows is described by them; one that only
        // changed rows is described by how many.
        if self.rows.is_empty()
            && let Some(affected) = self.affected
        {
            let unit = if affected == 1 { "row" } else { "rows" };
            return format!("{affected} {unit} affected in {milliseconds} ms");
        }

        let rows = self.row_count();
        let unit = if rows == 1 { "row" } else { "rows" };
        format!("{rows} {unit} in {milliseconds} ms")
    }
}

/// Placeholder shown for values no driver mapping covers yet.
pub fn unsupported(type_name: &str) -> Cell {
    Some(format!("<{type_name}>"))
}

/// `1` / `0`, which every engine reads back as a boolean and which matches how
/// MySQL and SQLite store one in the first place.
pub fn boolean(value: bool) -> String {
    if value { "1" } else { "0" }.to_string()
}

/// Binary columns are summarized rather than dumped into the grid.
pub fn blob(bytes: &[u8]) -> Cell {
    Some(format!("<{} bytes>", bytes.len()))
}

/// True for the `<3 bytes>` and `<TYPE>` stand-ins above, in a column whose
/// driver type is `type_name`.
///
/// The grid shows them, but they are a description of the value rather than
/// the value itself, so writing one back would corrupt the row.
///
/// Angle brackets alone are not enough to go on: a real value can be wrapped
/// in them too — `<a>hi</a>` from an `xml` column, or a plain `<nil>` in a
/// text one. A `<TYPE>` stand-in names the type the driver could not read,
/// which is the column's own type on Postgres and MySQL and the value's
/// storage class on SQLite, so only that name counts. A byte count counts in
/// any column, since SQLite stores a blob wherever it is put. With no type to
/// go on, the shape alone decides: one word, or a byte count, with no
/// brackets, parentheses, or commas of its own (a Postgres `circle` is
/// `<(1,2),3>`).
pub fn is_placeholder(cell: &Cell, type_name: &str) -> bool {
    let Some(value) = cell else {
        return false;
    };
    let Some(inner) = value.strip_prefix('<').and_then(|v| v.strip_suffix('>')) else {
        return false;
    };
    if inner.is_empty() || inner.contains(['<', '>', '(', ')', ',']) {
        return false;
    }
    if let Some((count, "bytes")) = inner.split_once(' ') {
        return count.chars().all(|c| c.is_ascii_digit());
    }
    let type_name = type_name.trim_matches('"');
    if type_name.is_empty() {
        // A type name is one word; `INT4[]` and `double precision` included.
        return true;
    }
    inner.eq_ignore_ascii_case(type_name) || SQLITE_STORAGE.contains(&inner)
}

/// The storage classes SQLite names a value by, which is the type its
/// stand-in carries whatever the column was declared as.
const SQLITE_STORAGE: [&str; 5] = ["INTEGER", "REAL", "TEXT", "BLOB", "NUMERIC"];

/// Column types whose values never survive a round trip through text.
pub fn is_binary_type(type_name: &str) -> bool {
    let name = type_name.trim_matches('"');
    // An array of a binary type is no more readable than one value of it.
    let name = name.strip_suffix("[]").unwrap_or(name);
    let ends_with_blob = name
        .len()
        .checked_sub(4)
        .and_then(|start| name.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case("BLOB"));
    name.eq_ignore_ascii_case("BYTEA")
        || ends_with_blob
        || name.eq_ignore_ascii_case("BINARY")
        || name.eq_ignore_ascii_case("VARBINARY")
        || name.eq_ignore_ascii_case("GEOMETRY")
}

/// Column types that hold raw bytes a file can replace, as a staged hex
/// string decoded on the way back in (see `sql::binary_placeholder`).
/// Narrower than [`is_binary_type`]: a `GEOMETRY` value is only meaningful
/// as WKB, and an array of a binary type is not one value, so neither is
/// offered a file to load — their dialogs stay read-only.
pub fn is_blob_type(type_name: &str) -> bool {
    let name = type_name.trim_matches('"').to_ascii_uppercase();
    name == "BYTEA" || name.ends_with("BLOB") || name == "BINARY" || name == "VARBINARY"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stand_ins_are_recognized() {
        assert!(is_placeholder(&blob(b"abc"), "BYTEA"));
        assert!(is_placeholder(&unsupported("XML"), "XML"));
        assert!(is_placeholder(&unsupported("INT4[]"), "INT4[]"));
        assert!(is_placeholder(&unsupported("tsvector"), ""));
        assert!(!is_placeholder(&Some("plain".into()), "TEXT"));
        assert!(!is_placeholder(&None, "TEXT"));
        // An `xml` document is a value, not a description of one.
        assert!(!is_placeholder(&Some("<a>hi</a>".into()), "xml"));
        assert!(!is_placeholder(&Some("<>".into()), ""));
        // Nor is a Postgres `circle`.
        assert!(!is_placeholder(&Some("<(1,2),3>".into()), "CIRCLE"));
    }

    #[test]
    fn a_bracketed_word_is_a_value_unless_it_names_the_column_type() {
        assert!(!is_placeholder(&Some("<nil>".into()), "TEXT"));
        assert!(!is_placeholder(&Some("<item>".into()), "VARCHAR"));
        assert!(is_placeholder(&Some("<tsvector>".into()), "TSVECTOR"));
        // SQLite names the value's storage class, not the declared type.
        assert!(is_placeholder(&unsupported("TEXT"), "VARCHAR(10)"));
        // A blob can sit in any SQLite column.
        assert!(is_placeholder(&blob(b"abc"), "TEXT"));
    }

    #[test]
    fn blob_types_are_the_ones_a_file_can_replace() {
        assert!(is_blob_type("BYTEA"));
        assert!(is_blob_type("BLOB"));
        assert!(is_blob_type("LONGBLOB"));
        assert!(is_blob_type("BINARY"));
        assert!(is_blob_type("VARBINARY"));
        assert!(
            !is_blob_type("GEOMETRY"),
            "geometry bytes are WKB, not a file"
        );
        assert!(!is_blob_type("BYTEA[]"), "an array is not one value");
        assert!(!is_blob_type("TEXT"));
    }

    #[test]
    fn messages_say_their_level_and_code() {
        let warning = QueryMessage {
            level: "Warning".into(),
            code: Some("1265".into()),
            text: "Data truncated for column 'v'".into(),
        };
        assert_eq!(
            warning.display(),
            "Warning 1265: Data truncated for column 'v'"
        );
        let note = QueryMessage {
            level: "Note".into(),
            code: None,
            text: "Table does not exist".into(),
        };
        assert_eq!(note.display(), "Note: Table does not exist");
    }

    #[test]
    fn binary_types_are_recognized() {
        for name in ["BLOB", "bytea", "LONGBLOB", "VarBinary", "BYTEA[]"] {
            assert!(is_binary_type(name), "{name} should be binary");
        }
        for name in ["TEXT", "INT4", "VARCHAR"] {
            assert!(!is_binary_type(name), "{name} should not be binary");
        }
    }
}
