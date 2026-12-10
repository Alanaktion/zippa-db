//! What a column of text holds, and what a column's type expects.
//!
//! Two directions, one vocabulary ([`ValueKind`]): a new table's column
//! types are inferred from a sample of the file, and an existing column's
//! type tells the import how to prepare a field for it (an empty field, a
//! `yes`/`no` for a boolean).

use crate::db::config::Engine;

/// The shape of a column's values, as far as an import cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    Integer,
    /// Fixed-point, as it was written (`12.50`).
    Decimal,
    /// Written with an exponent (`1.5e3`), so floating point.
    Float,
    Boolean,
    Date,
    Timestamp,
    /// A timestamp with a UTC offset or `Z`.
    TimestampTz,
    Text,
    /// Bytes: a CSV field has no agreed way to hold them, so an import
    /// cannot write one.
    Binary,
    /// Anything else (JSON, arrays, UUIDs, enums, …): bound as written and
    /// left to the server.
    Other,
}

impl ValueKind {
    /// Whether an empty field is an empty string rather than nothing.
    pub fn is_textual(self) -> bool {
        matches!(self, ValueKind::Text)
    }
}

/// The kind of a column from its type name as the catalog spells it.
pub fn kind_of(type_name: &str) -> ValueKind {
    let lower = type_name.trim().to_ascii_lowercase();
    let base = lower.split('(').next().unwrap_or("").trim();
    let base = ["zerofill", "unsigned", "signed"]
        .iter()
        .fold(base, |base, word| base.trim_end_matches(word).trim());
    if lower.ends_with("[]") {
        return ValueKind::Other;
    }
    // MySQL's boolean is `tinyint(1)`; any other width is a number.
    if lower.starts_with("tinyint(1)") || lower == "bit(1)" || lower == "bit" {
        return ValueKind::Boolean;
    }
    match base {
        "bool" | "boolean" => ValueKind::Boolean,
        "int" | "integer" | "int2" | "int4" | "int8" | "smallint" | "bigint" | "tinyint"
        | "mediumint" | "serial" | "bigserial" | "smallserial" => ValueKind::Integer,
        "numeric" | "decimal" | "money" | "dec" | "fixed" => ValueKind::Decimal,
        "real" | "float" | "float4" | "float8" | "double" | "double precision" => ValueKind::Float,
        "date" => ValueKind::Date,
        "timestamptz" | "timestamp with time zone" => ValueKind::TimestampTz,
        "timestamp" | "timestamp without time zone" | "datetime" => ValueKind::Timestamp,
        "text" | "varchar" | "character varying" | "char" | "character" | "bpchar" | "nchar"
        | "nvarchar" | "tinytext" | "mediumtext" | "longtext" | "clob" | "string" | "citext"
        | "name" => ValueKind::Text,
        "bytea" | "blob" | "tinyblob" | "mediumblob" | "longblob" | "binary" | "varbinary" => {
            ValueKind::Binary
        }
        _ => ValueKind::Other,
    }
}

/// What a sample says a new column should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inferred {
    pub kind: ValueKind,
    /// The engine's spelling of it, editable in the dialog.
    pub type_name: String,
}

/// Infer a column type from `values`, ignoring empty fields. A column with
/// no values at all is text.
pub fn infer<'a>(engine: Engine, values: impl IntoIterator<Item = &'a str>) -> Inferred {
    let mut candidates = Candidates::all();
    let mut seen = false;
    let mut widest_integer = 0i64;
    let mut digits = 0usize;
    let mut scale = 0usize;
    for value in values {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        seen = true;
        if candidates.integer {
            match integer(value) {
                Some(number) => widest_integer = widest_integer.max(number.unsigned_abs() as i64),
                None => candidates.integer = false,
            }
        }
        if candidates.decimal {
            match decimal(value) {
                Some((whole, fraction)) => {
                    digits = digits.max(whole);
                    scale = scale.max(fraction);
                }
                None => candidates.decimal = false,
            }
        }
        if candidates.float && !float(value) {
            candidates.float = false;
        }
        if candidates.boolean && boolean(value).is_none() {
            candidates.boolean = false;
        }
        if candidates.date && !is_date(value) {
            candidates.date = false;
        }
        if candidates.timestamp || candidates.timestamptz {
            match is_timestamp(value) {
                Some(true) => candidates.timestamp = false,
                Some(false) => candidates.timestamptz = false,
                None => {
                    candidates.timestamp = false;
                    candidates.timestamptz = false;
                }
            }
        }
    }

    let kind = if !seen {
        ValueKind::Text
    } else if candidates.integer {
        ValueKind::Integer
    } else if candidates.decimal {
        ValueKind::Decimal
    } else if candidates.float {
        ValueKind::Float
    } else if candidates.boolean {
        ValueKind::Boolean
    } else if candidates.date {
        ValueKind::Date
    } else if candidates.timestamp {
        ValueKind::Timestamp
    } else if candidates.timestamptz {
        ValueKind::TimestampTz
    } else {
        ValueKind::Text
    };
    let big = widest_integer > i32::MAX as i64;
    Inferred {
        kind,
        type_name: type_name(engine, kind, big, digits, scale),
    }
}

/// The engine's name for a new column of `kind`.
fn type_name(engine: Engine, kind: ValueKind, big: bool, digits: usize, scale: usize) -> String {
    match (engine, kind) {
        (Engine::Postgres, ValueKind::Integer) => if big { "bigint" } else { "integer" }.into(),
        (Engine::MySql, ValueKind::Integer) => if big { "BIGINT" } else { "INT" }.into(),
        (Engine::Sqlite, ValueKind::Integer) => "INTEGER".into(),
        (Engine::Postgres, ValueKind::Decimal) => "numeric".into(),
        (Engine::MySql, ValueKind::Decimal) => {
            // Room for the widest value seen, plus a little; MySQL's limits
            // are 65 digits with at most 30 after the point.
            let scale = scale.min(30);
            let precision = (digits + scale + 2).clamp(10, 65);
            format!("DECIMAL({precision},{scale})")
        }
        (Engine::Sqlite, ValueKind::Decimal) => "NUMERIC".into(),
        (Engine::Postgres, ValueKind::Float) => "double precision".into(),
        (Engine::MySql, ValueKind::Float) => "DOUBLE".into(),
        (Engine::Sqlite, ValueKind::Float) => "REAL".into(),
        (Engine::Postgres, ValueKind::Boolean) => "boolean".into(),
        (Engine::MySql, ValueKind::Boolean) => "BOOLEAN".into(),
        (Engine::Sqlite, ValueKind::Boolean) => "BOOLEAN".into(),
        (Engine::Postgres, ValueKind::Date) => "date".into(),
        (_, ValueKind::Date) => "DATE".into(),
        (Engine::Postgres, ValueKind::Timestamp) => "timestamp".into(),
        (Engine::Postgres, ValueKind::TimestampTz) => "timestamptz".into(),
        (_, ValueKind::Timestamp | ValueKind::TimestampTz) => "DATETIME".into(),
        (Engine::Postgres, _) => "text".into(),
        (_, _) => "TEXT".into(),
    }
}

struct Candidates {
    integer: bool,
    decimal: bool,
    float: bool,
    boolean: bool,
    date: bool,
    timestamp: bool,
    timestamptz: bool,
}

impl Candidates {
    fn all() -> Self {
        Self {
            integer: true,
            decimal: true,
            float: true,
            boolean: true,
            date: true,
            timestamp: true,
            timestamptz: true,
        }
    }
}

/// A whole number without a leading zero: `007` is a code, not a seven, and
/// would lose its zeros as an integer.
fn integer(value: &str) -> Option<i64> {
    let digits = value.strip_prefix(['-', '+']).unwrap_or(value);
    if digits.len() > 1 && digits.starts_with('0') {
        return None;
    }
    value.parse::<i64>().ok()
}

/// A fixed-point number: digits before and after the point.
fn decimal(value: &str) -> Option<(usize, usize)> {
    let unsigned = value.strip_prefix(['-', '+']).unwrap_or(value);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() && fraction.is_empty()
        || !digits(whole)
        || !digits(fraction)
        || (whole.len() > 1 && whole.starts_with('0'))
    {
        return None;
    }
    Some((whole.len(), fraction.len()))
}

/// A fixed-point number, or one with an exponent. `inf` and `NaN` parse
/// as floats too, but in a CSV they are text more often than not.
fn float(value: &str) -> bool {
    if decimal(value).is_some() {
        return true;
    }
    value.bytes().any(|byte| byte == b'e' || byte == b'E')
        && value.bytes().any(|byte| byte.is_ascii_digit())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'+' | b'e' | b'E'))
        && value.parse::<f64>().is_ok()
}

/// A boolean's common spellings, read as `true`/`false`.
pub fn boolean(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "t" | "yes" | "y" | "on" => Some(true),
        "false" | "f" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

/// `YYYY-MM-DD`.
pub fn is_date(value: &str) -> bool {
    value.len() == 10 && value.parse::<jiff::civil::Date>().is_ok()
}

/// `YYYY-MM-DD HH:MM[:SS[.fff]]`, with a `T` or a space: `Some(true)` with
/// an offset or `Z`, `Some(false)` without.
pub fn is_timestamp(value: &str) -> Option<bool> {
    if value.len() < 16
        || !value
            .as_bytes()
            .get(10)
            .is_some_and(|b| *b == b' ' || *b == b'T')
    {
        return None;
    }
    // The offset first: jiff's civil parser takes a numeric offset and
    // throws it away, which would read `…+02:00` as a wall-clock time.
    if value.parse::<jiff::Timestamp>().is_ok() {
        return Some(true);
    }
    if value.parse::<jiff::civil::DateTime>().is_ok() {
        return Some(false);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(values: &[&str]) -> ValueKind {
        infer(Engine::Postgres, values.iter().copied()).kind
    }

    #[test]
    fn a_sample_reads_as_the_narrowest_kind_that_fits_every_value() {
        assert_eq!(kind(&["1", "-2", "", "30"]), ValueKind::Integer);
        assert_eq!(kind(&["1", "2.50"]), ValueKind::Decimal);
        assert_eq!(kind(&["1.5e3", "2"]), ValueKind::Float);
        assert_eq!(kind(&["yes", "No", "TRUE"]), ValueKind::Boolean);
        assert_eq!(kind(&["2024-01-02", "1999-12-31"]), ValueKind::Date);
        assert_eq!(
            kind(&["2024-01-02 03:04:05", "2024-01-02T03:04"]),
            ValueKind::Timestamp
        );
        assert_eq!(kind(&["2024-01-02T03:04:05Z"]), ValueKind::TimestampTz);
        assert_eq!(
            kind(&["2024-01-02 03:04:05+02:00", "2024-03-31 01:30:00+01"]),
            ValueKind::TimestampTz
        );
        assert_eq!(kind(&["1", "x"]), ValueKind::Text);
        assert_eq!(kind(&["", " "]), ValueKind::Text);
    }

    #[test]
    fn leading_zeros_keep_a_code_as_text() {
        assert_eq!(kind(&["007", "123"]), ValueKind::Text);
        assert_eq!(kind(&["0", "0.5"]), ValueKind::Decimal);
    }

    #[test]
    fn integers_past_32_bits_widen() {
        assert_eq!(infer(Engine::Postgres, ["3000000000"]).type_name, "bigint");
        assert_eq!(infer(Engine::MySql, ["30"]).type_name, "INT");
        assert_eq!(infer(Engine::MySql, ["123.45"]).type_name, "DECIMAL(10,2)");
        assert_eq!(infer(Engine::Sqlite, ["x"]).type_name, "TEXT");
    }

    #[test]
    fn a_column_type_is_read_as_a_kind() {
        assert_eq!(kind_of("integer"), ValueKind::Integer);
        assert_eq!(kind_of("int unsigned"), ValueKind::Integer);
        assert_eq!(kind_of("character varying(255)"), ValueKind::Text);
        assert_eq!(kind_of("tinyint(1)"), ValueKind::Boolean);
        assert_eq!(kind_of("tinyint(4)"), ValueKind::Integer);
        assert_eq!(kind_of("numeric(10,2)"), ValueKind::Decimal);
        assert_eq!(kind_of("timestamp with time zone"), ValueKind::TimestampTz);
        assert_eq!(kind_of("bytea"), ValueKind::Binary);
        assert_eq!(kind_of("jsonb"), ValueKind::Other);
        assert_eq!(kind_of("integer[]"), ValueKind::Other);
    }
}
