//! Whether a query result can be written back, and to which table.
//!
//! A query tab's result is editable when its rows map back to rows of one
//! table without guessing: the driver names the table and column each result
//! column was read from ([`ColumnSource`]), the statement is a plain read
//! ([`crate::db::statement::edit_blocker`]), and the table's whole primary
//! key is among the columns. The first table in the result that qualifies is
//! the one written to; every other column — another table's, or computed —
//! is shown read-only with the reason. New rows and deletions are offered
//! only when no other table is in the result, since in a join "delete this
//! row" could mean either side.
//!
//! The driver names a table, not the place it has in the statement, so the
//! statement's own table references ([`crate::db::statement::table_references`])
//! are checked too: a table read through a view, or named twice under two
//! aliases, is never written to, and new rows and deletions need it to be
//! the only relation the statement reads.
//!
//! [`plan`] decides from what the driver, the catalog, and the statement
//! said, with no connection, so the rules are unit-tested here;
//! [`crate::db::Connection::edit_target`] gathers the inputs.

use std::collections::HashMap;

use super::query::ColumnSource;

/// A table a result column came from: its schema (or database), if the
/// driver named one, and its name.
pub type TableRef = (Option<String>, String);

/// What can be written back from a result, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditTarget {
    /// The table written to.
    pub schema: Option<String>,
    pub table: String,
    /// The table's own column name for each result column, at the same
    /// index, when that column is the target table's and can be written;
    /// `None` for a read-only column.
    pub columns: Vec<Option<String>>,
    /// Result columns holding the primary key, in key order.
    pub key: Vec<usize>,
    /// Whether new rows and deletions are offered: no other table is in the
    /// result.
    pub rows: bool,
    /// Why each read-only column is read-only, by result index.
    pub read_only: Vec<(usize, String)>,
}

impl EditTarget {
    /// The table's name as the user knows it, for messages.
    pub fn display_table(&self) -> String {
        display(&(self.schema.clone(), self.table.clone()))
    }
}

/// Whether a result can be edited, and if not, why — in words for the user,
/// to follow "This result is read-only: ".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Editability {
    Editable(EditTarget),
    ReadOnly(String),
}

/// What a table's primary key lookup answered: its columns in key order
/// (empty when it has none), or why it could not be looked up.
pub type KeyLookup = Result<Vec<String>, String>;

/// The tables `sources` read from, each once, in the order they first
/// appear.
pub fn tables(sources: &[ColumnSource]) -> Vec<TableRef> {
    let mut tables: Vec<TableRef> = Vec::new();
    for source in sources {
        if let ColumnSource::Table { schema, table, .. } = source {
            let table = (schema.clone(), table.clone());
            if !tables.contains(&table) {
                tables.push(table);
            }
        }
    }
    tables
}

/// Decide what can be written back from a result whose columns came from
/// `sources` (already resolved: no [`ColumnSource::Relation`] left), given
/// each table's primary key in `keys` and the relations the statement
/// itself names in `references` (lower-cased last name parts, see
/// [`crate::db::statement::table_references`]).
pub fn plan(
    sources: &[ColumnSource],
    keys: &HashMap<TableRef, KeyLookup>,
    references: &[String],
) -> Editability {
    let tables = tables(sources);
    if tables.is_empty() {
        return Editability::ReadOnly("none of its columns is read straight from a table".into());
    }

    let mut first_reason = None;
    for table in &tables {
        match target_for(table, sources, keys.get(table), references) {
            Ok(target) => return Editability::Editable(target),
            Err(reason) => {
                first_reason.get_or_insert(reason);
            }
        }
    }
    Editability::ReadOnly(first_reason.unwrap_or_default())
}

/// The table's name as the user knows it: qualified when the driver named a
/// schema.
fn display(table: &TableRef) -> String {
    match &table.0 {
        Some(schema) => format!("{schema}.{}", table.1),
        None => table.1.clone(),
    }
}

/// `table` as the result's write target, or why it cannot be.
fn target_for(
    table: &TableRef,
    sources: &[ColumnSource],
    key: Option<&KeyLookup>,
    references: &[String],
) -> Result<EditTarget, String> {
    let name = display(table);
    // The driver reports a view's column as its base table's, and an aliased
    // self-join's columns under one table name: only the statement can tell
    // which place in it a row came from.
    let named = table.1.to_lowercase();
    match references.iter().filter(|r| **r == named).count() {
        0 => {
            return Err(format!(
                "it reads {name} through a view or subquery, so its rows may not be the table's own"
            ));
        }
        1 => {}
        _ => return Err(format!("{name} appears in it more than once")),
    }
    let key = match key {
        Some(Ok(key)) if !key.is_empty() => key,
        Some(Ok(_)) => return Err(format!("{name} has no primary key")),
        Some(Err(reason)) => return Err(reason.clone()),
        None => return Err(format!("the primary key of {name} could not be read")),
    };

    // Which result column holds each of the table's columns. A column seen
    // twice means the table is in the result twice — a self-join — and
    // nothing says which copy a row's edit is about.
    let mut positions: HashMap<&str, usize> = HashMap::new();
    for (index, source) in sources.iter().enumerate() {
        if let ColumnSource::Table {
            schema,
            table: from,
            column,
        } = source
            && (schema, from) == (&table.0, &table.1)
            && positions.insert(column.as_str(), index).is_some()
        {
            return Err(format!(
                "{name} appears in it more than once, or one of its columns does"
            ));
        }
    }

    let mut key_positions = Vec::with_capacity(key.len());
    let mut missing = Vec::new();
    for column in key {
        match positions.get(column.as_str()) {
            Some(index) => key_positions.push(*index),
            None => missing.push(column.as_str()),
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "it does not include the primary key of {name} ({}); add it to the SELECT to edit",
            missing.join(", ")
        ));
    }

    let mut columns = Vec::with_capacity(sources.len());
    let mut read_only = Vec::new();
    let mut other_tables = false;
    for (index, source) in sources.iter().enumerate() {
        match source {
            ColumnSource::Table {
                schema,
                table: from,
                column,
            } if (schema, from) == (&table.0, &table.1) => columns.push(Some(column.clone())),
            ColumnSource::Table { schema, table, .. } => {
                other_tables = true;
                columns.push(None);
                let other = display(&(schema.clone(), table.clone()));
                read_only.push((
                    index,
                    format!("Read-only: from {other}; only {name} is edited here"),
                ));
            }
            _ => {
                columns.push(None);
                read_only.push((index, "Read-only: computed, not read from a table".into()));
            }
        }
    }

    Ok(EditTarget {
        schema: table.0.clone(),
        table: table.1.clone(),
        columns,
        key: key_positions,
        // A relation in the statement that adds no column still multiplies
        // or filters rows (`… JOIN entries e ON …`), so a deletion could
        // remove a row shown more than once.
        rows: !other_tables && references.len() == 1,
        read_only,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(table: &str, column: &str) -> ColumnSource {
        ColumnSource::Table {
            schema: None,
            table: table.into(),
            column: column.into(),
        }
    }

    fn keys(entries: &[(&str, &[&str])]) -> HashMap<TableRef, KeyLookup> {
        entries
            .iter()
            .map(|(table, key)| {
                (
                    (None, table.to_string()),
                    Ok(key.iter().map(|c| c.to_string()).collect()),
                )
            })
            .collect()
    }

    /// The plan for a statement naming each source table once.
    fn plan(sources: &[ColumnSource], keys: &HashMap<TableRef, KeyLookup>) -> Editability {
        let references: Vec<String> = tables(sources)
            .into_iter()
            .map(|(_, table)| table.to_lowercase())
            .collect();
        super::plan(sources, keys, &references)
    }

    fn editable(result: Editability) -> EditTarget {
        match result {
            Editability::Editable(target) => target,
            Editability::ReadOnly(reason) => panic!("read-only: {reason}"),
        }
    }

    fn reason(result: Editability) -> String {
        match result {
            Editability::Editable(target) => panic!("editable: {target:?}"),
            Editability::ReadOnly(reason) => reason,
        }
    }

    #[test]
    fn one_table_with_its_key_is_editable_rows_and_all() {
        let sources = [col("runners", "id"), col("runners", "name")];
        let target = editable(plan(&sources, &keys(&[("runners", &["id"])])));
        assert_eq!(target.table, "runners");
        assert_eq!(target.key, vec![0]);
        assert_eq!(target.columns, vec![Some("id".into()), Some("name".into())]);
        assert!(target.rows);
        assert!(target.read_only.is_empty());
    }

    #[test]
    fn an_alias_writes_the_column_it_came_from() {
        // `select id, name as runner from runners`: the driver names the
        // table's own column, not the alias.
        let sources = [col("runners", "id"), col("runners", "name")];
        let target = editable(plan(&sources, &keys(&[("runners", &["id"])])));
        assert_eq!(target.columns[1].as_deref(), Some("name"));
    }

    #[test]
    fn a_computed_column_is_read_only_but_rows_stay_editable() {
        let sources = [
            col("runners", "id"),
            ColumnSource::Expression,
            col("runners", "name"),
        ];
        let target = editable(plan(&sources, &keys(&[("runners", &["id"])])));
        assert_eq!(target.columns[1], None);
        assert_eq!(target.read_only.len(), 1);
        assert!(target.read_only[0].1.contains("computed"));
        assert!(target.rows);
    }

    #[test]
    fn a_join_edits_the_first_table_with_its_key_and_no_rows() {
        let sources = [
            col("entries", "id"),
            col("entries", "bib"),
            col("races", "name"),
        ];
        let target = editable(plan(
            &sources,
            &keys(&[("entries", &["id"]), ("races", &["id"])]),
        ));
        assert_eq!(target.table, "entries");
        assert_eq!(target.columns[2], None);
        assert!(target.read_only[0].1.contains("from races"));
        assert!(!target.rows, "a join offers no new rows or deletions");
    }

    #[test]
    fn a_join_falls_to_the_next_table_whose_key_is_there() {
        let sources = [
            col("races", "name"),
            col("entries", "id"),
            col("entries", "bib"),
        ];
        let target = editable(plan(
            &sources,
            &keys(&[("entries", &["id"]), ("races", &["id"])]),
        ));
        assert_eq!(target.table, "entries");
        assert_eq!(target.key, vec![1]);
    }

    #[test]
    fn a_missing_key_names_the_columns_to_add() {
        let sources = [col("runners", "name")];
        let why = reason(plan(&sources, &keys(&[("runners", &["id"])])));
        assert!(why.contains("primary key of runners (id)"), "{why}");
    }

    #[test]
    fn a_composite_key_needs_every_part() {
        let sources = [col("splits", "race_id"), col("splits", "time")];
        let why = reason(plan(&sources, &keys(&[("splits", &["race_id", "bib"])])));
        assert!(why.contains("(bib)"), "{why}");

        let sources = [
            col("splits", "bib"),
            col("splits", "race_id"),
            col("splits", "time"),
        ];
        let target = editable(plan(&sources, &keys(&[("splits", &["race_id", "bib"])])));
        assert_eq!(target.key, vec![1, 0], "in key order");
    }

    #[test]
    fn no_primary_key_is_no_edit() {
        let sources = [col("log", "line")];
        let why = reason(plan(&sources, &keys(&[("log", &[])])));
        assert_eq!(why, "log has no primary key");
    }

    #[test]
    fn a_self_join_is_never_guessed_at() {
        let sources = [
            col("people", "id"),
            col("people", "name"),
            col("people", "id"),
        ];
        let why = reason(plan(&sources, &keys(&[("people", &["id"])])));
        assert!(why.contains("more than once"), "{why}");
    }

    #[test]
    fn an_aliased_self_join_is_never_guessed_at() {
        // `select a.name, b.id from people a join people b on b.id = a.manager_id`:
        // the columns differ, but the statement names the table twice.
        let sources = [col("people", "name"), col("people", "id")];
        let references = ["people".to_string(), "people".to_string()];
        let why = reason(super::plan(
            &sources,
            &keys(&[("people", &["id"])]),
            &references,
        ));
        assert!(why.contains("more than once"), "{why}");
    }

    #[test]
    fn a_table_read_through_a_view_is_not_edited() {
        // `select id, name from v`, where `v` groups `items`: the driver
        // names `items`, the statement only `v`.
        let sources = [col("items", "id"), col("items", "name")];
        let why = reason(super::plan(
            &sources,
            &keys(&[("items", &["id"])]),
            &["v".to_string()],
        ));
        assert!(why.contains("through a view"), "{why}");
    }

    #[test]
    fn a_join_that_adds_no_column_still_offers_no_rows() {
        let sources = [col("people", "id"), col("people", "name")];
        let target = editable(super::plan(
            &sources,
            &keys(&[("people", &["id"])]),
            &["people".to_string(), "entries".to_string()],
        ));
        assert!(!target.rows);
        assert_eq!(target.columns[1].as_deref(), Some("name"));
    }

    #[test]
    fn only_computed_columns_is_read_only() {
        let why = reason(plan(&[ColumnSource::Expression], &HashMap::new()));
        assert!(why.contains("none of its columns"), "{why}");
    }

    #[test]
    fn a_failed_key_lookup_says_why() {
        let sources = [col("t", "id")];
        let mut keys = HashMap::new();
        keys.insert(
            (None, "t".to_string()),
            Err("t is in an attached database".to_string()),
        );
        assert_eq!(
            reason(plan(&sources, &keys)),
            "t is in an attached database"
        );
    }

    #[test]
    fn a_schema_qualifies_the_table() {
        let sources = [ColumnSource::Table {
            schema: Some("billing".into()),
            table: "invoices".into(),
            column: "id".into(),
        }];
        let mut keys = HashMap::new();
        keys.insert(
            (Some("billing".to_string()), "invoices".to_string()),
            Ok(vec!["id".to_string()]),
        );
        let target = editable(plan(&sources, &keys));
        assert_eq!(target.display_table(), "billing.invoices");
    }
}
