//! The `UPDATE` / `INSERT` / `DELETE` a staged grid edit becomes.
//!
//! Shared by the table view, which writes one table it opened, and a query
//! tab's editable result, which writes the one table its rows were traced
//! back to: both address a row by its key and bind every value as text
//! through [`typed_placeholder`]. Two exceptions, the same for both: a
//! value that reads as one of [`keyword_literal`]'s keywords (`NOW()` and
//! its kin) is pasted in as that keyword, and a staged value on a blob
//! column is the value dialog's hex, decoded on the server through
//! [`binary_placeholder`].

use super::query::{Cell, is_blob_type};
use super::{Engine, binary_placeholder, keyword_literal, quote_identifier, typed_placeholder};

/// One column a write sets: its name in the table (unquoted), its driver
/// type, and the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub column: String,
    pub type_name: String,
    pub value: Cell,
}

/// One part of what addresses a row: the left-hand side as SQL (a quoted
/// column, or the engine's own `ctid` / `rowid`), the type to cast the
/// value to, and the value as the server last had it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPart {
    pub left: String,
    pub type_name: String,
    pub value: String,
}

/// `update target set … where key`, or `None` with nothing to set.
pub fn update(
    engine: Engine,
    target: &str,
    set: &[Assignment],
    key: &[KeyPart],
) -> Option<(String, Vec<Cell>)> {
    if set.is_empty() || key.is_empty() {
        return None;
    }
    let mut params: Vec<Cell> = Vec::with_capacity(set.len() + key.len());
    let assignments: Vec<String> = set
        .iter()
        .map(|assignment| {
            let column = quote_identifier(&assignment.column, engine);
            format!("{column} = {}", value_sql(engine, assignment, &mut params))
        })
        .collect();
    let conditions = key_conditions(engine, key, &mut params);
    Some((
        format!(
            "update {target} set {} where {}",
            assignments.join(", "),
            conditions.join(" and ")
        ),
        params,
    ))
}

/// `insert into target (…) values (…)`, or `None` with nothing typed.
///
/// Columns nobody typed into are left out, so the server fills them in
/// itself: leaving them out is the only way to get a default or a
/// generated key.
pub fn insert(engine: Engine, target: &str, cells: &[Assignment]) -> Option<(String, Vec<Cell>)> {
    if cells.is_empty() || cells.iter().any(|cell| cell.column.is_empty()) {
        return None;
    }
    let mut params: Vec<Cell> = Vec::with_capacity(cells.len());
    let columns: Vec<String> = cells
        .iter()
        .map(|cell| quote_identifier(&cell.column, engine))
        .collect();
    let values: Vec<String> = cells
        .iter()
        .map(|cell| value_sql(engine, cell, &mut params))
        .collect();
    Some((
        format!(
            "insert into {target} ({}) values ({})",
            columns.join(", "),
            values.join(", ")
        ),
        params,
    ))
}

/// `delete from target where key`, or `None` with no key to address it by.
pub fn delete(engine: Engine, target: &str, key: &[KeyPart]) -> Option<(String, Vec<Cell>)> {
    if key.is_empty() {
        return None;
    }
    let mut params: Vec<Cell> = Vec::with_capacity(key.len());
    let conditions = key_conditions(engine, key, &mut params);
    Some((
        format!("delete from {target} where {}", conditions.join(" and ")),
        params,
    ))
}

/// `key = $n and …`, binding each key value onto `params`.
pub fn key_conditions(engine: Engine, key: &[KeyPart], params: &mut Vec<Cell>) -> Vec<String> {
    key.iter()
        .map(|part| {
            params.push(Some(part.value.clone()));
            format!(
                "{} = {}",
                part.left,
                typed_placeholder(engine, params.len(), &part.type_name)
            )
        })
        .collect()
}

/// What one written value is in the statement: the keyword itself, or a
/// placeholder bound to it.
fn value_sql(engine: Engine, assignment: &Assignment, params: &mut Vec<Cell>) -> String {
    // A recognized keyword is pasted as written: bound as a parameter, a
    // driver would quote it as text instead of evaluating it.
    if let Some(keyword) = assignment.value.as_deref().and_then(keyword_literal) {
        return keyword.to_string();
    }
    params.push(assignment.value.clone());
    // A staged value on a blob column is hex from the value dialog — the
    // only path that can stage one, since binary columns cannot be typed
    // into — so it is decoded on the way in rather than stored as the hex
    // characters.
    if is_blob_type(&assignment.type_name) {
        binary_placeholder(engine, params.len())
    } else {
        typed_placeholder(engine, params.len(), &assignment.type_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(column: &str, type_name: &str, value: Cell) -> Assignment {
        Assignment {
            column: column.into(),
            type_name: type_name.into(),
            value,
        }
    }

    fn id(value: &str) -> KeyPart {
        KeyPart {
            left: "\"id\"".into(),
            type_name: "INT4".into(),
            value: value.into(),
        }
    }

    #[test]
    fn an_update_binds_values_before_the_key() {
        let (sql, params) = update(
            Engine::Postgres,
            "\"runners\"",
            &[
                set("name", "TEXT", Some("Ada".into())),
                set("bib", "INT4", None),
            ],
            &[id("7")],
        )
        .unwrap();
        assert_eq!(
            sql,
            "update \"runners\" set name = cast($1 as TEXT), bib = cast($2 as INT4) \
             where \"id\" = cast($3 as INT4)"
        );
        assert_eq!(params, vec![Some("Ada".into()), None, Some("7".into())]);
    }

    #[test]
    fn nothing_to_set_or_no_key_is_no_statement() {
        assert!(update(Engine::Sqlite, "t", &[], &[id("1")]).is_none());
        assert!(update(Engine::Sqlite, "t", &[set("a", "TEXT", None)], &[]).is_none());
        assert!(delete(Engine::Sqlite, "t", &[]).is_none());
        assert!(insert(Engine::Sqlite, "t", &[]).is_none());
    }

    #[test]
    fn a_keyword_is_pasted_rather_than_bound() {
        let (sql, params) = insert(
            Engine::MySql,
            "`events`",
            &[
                set("name", "VARCHAR", Some("Rodeo".into())),
                set("created", "DATETIME", Some("NOW()".into())),
            ],
        )
        .unwrap();
        assert_eq!(
            sql,
            "insert into `events` (name, created) values (?, NOW())"
        );
        assert_eq!(params, vec![Some("Rodeo".into())]);
    }

    #[test]
    fn a_delete_addresses_the_row_by_its_key() {
        let (sql, params) = delete(Engine::Sqlite, "\"t\"", &[id("3")]).unwrap();
        assert_eq!(sql, "delete from \"t\" where \"id\" = ?");
        assert_eq!(params, vec![Some("3".into())]);
    }
}
