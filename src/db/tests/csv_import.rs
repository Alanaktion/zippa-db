//! Importing a CSV file into a table, on SQLite.
//!
//! The pure parts (sniffing, inference, mapping, SQL) are tested beside
//! their modules; these run the whole path — file, dedicated connection,
//! transactions, savepoints — against a real database file.

use super::*;

use crate::db::OnError;
use crate::db::import::delimited::CsvOptions;
use crate::db::import::mapping::{
    OnConflict, Source, TableImport, TargetColumn, TargetTable, ValueOptions,
};
use crate::db::import::table::{TableProgress, TableSummary, rejected_csv};

/// A CSV file in a scratch directory, removed with the guard.
struct CsvFile {
    dir: PathBuf,
    path: PathBuf,
}

impl CsvFile {
    fn new(name: &str, bytes: &[u8]) -> Self {
        let dir = env::temp_dir().join(format!("zippa-db-csv-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("could not create the scratch directory");
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("could not write the CSV file");
        Self { dir, path }
    }
}

impl Drop for CsvFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// An import of `file` into `items`, mapped the way the dialog would map
/// a file headed `id,name,score`.
async fn items_import(connection: &Connection, file: &CsvFile) -> TableImport {
    let columns = connection
        .import_columns(&table("items"))
        .await
        .expect("could not read the columns");
    let headers = ["id", "name", "score"].map(str::to_string);
    let sources = crate::db::import::mapping::auto_map(&columns, &headers, true);
    TableImport {
        path: file.path.clone(),
        csv: CsvOptions::default(),
        values: ValueOptions::default(),
        table: TargetTable {
            schema: None,
            name: "items".into(),
            create: false,
        },
        columns: columns.into_iter().zip(sources).collect(),
        on_error: OnError::Rollback,
        on_conflict: OnConflict::Fail,
        empty_first: false,
    }
}

async fn run(connection: &Connection, import: TableImport, check: Option<usize>) -> TableSummary {
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel::<TableProgress>();
    connection
        .import_table(import, check, sender)
        .await
        .expect("the import should run")
}

async fn names(connection: &Connection) -> Vec<String> {
    connection
        .run_query("SELECT coalesce(name, 'NULL') FROM items ORDER BY id")
        .await
        .expect("could not read the table")
        .rows
        .into_iter()
        .map(|row| row[0].clone().unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn an_existing_tables_columns_say_what_they_need() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let columns = connection
        .import_columns(&table("items"))
        .await
        .expect("could not read the columns");
    let id = &columns[0];
    assert_eq!(id.name, "id");
    assert!(id.primary_key);
    // `INTEGER PRIMARY KEY` is the rowid, which SQLite fills in.
    assert!(id.has_default);
    assert!(!id.required());
    let payload = columns
        .iter()
        .find(|column| column.name == "payload")
        .expect("payload");
    assert_eq!(payload.kind, crate::db::import::infer::ValueKind::Binary);
    connection.close().await;
}

#[tokio::test]
async fn rows_are_imported_through_the_mapping() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let file = CsvFile::new(
        "items.csv",
        b"id,name,score\n3,gamma,2.5\n4,NULL,\n5,\"now()\",7\n",
    );
    let import = items_import(&connection, &file).await;
    assert!(import.problems().is_empty(), "{:?}", import.problems());

    let summary = run(&connection, import, None).await;
    assert_eq!(summary.rows_written, 3);
    assert!(summary.errors.is_empty(), "{:?}", summary.errors);

    // A cell reading NULL or now() is that text, not a value or a call.
    assert_eq!(
        names(&connection).await,
        ["alpha", "NULL", "gamma", "NULL", "now()"]
    );
    let score = connection
        .run_query("SELECT score IS NULL FROM items WHERE id = 4")
        .await
        .expect("read");
    assert_eq!(
        score.rows[0][0].as_deref(),
        Some("1"),
        "an empty number is NULL"
    );
    let literal = connection
        .run_query("SELECT name IS NULL FROM items WHERE id = 4")
        .await
        .expect("read");
    assert_eq!(
        literal.rows[0][0].as_deref(),
        Some("0"),
        "the text NULL is not NULL"
    );
    connection.close().await;
}

#[tokio::test]
async fn a_bad_row_rolls_back_the_whole_import() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    // The second row is short a field.
    let file = CsvFile::new("items.csv", b"id,name,score\n3,gamma,1\n9\n4,delta,1\n");
    let mut import = items_import(&connection, &file).await;
    import.empty_first = true;

    let summary = run(&connection, import, None).await;
    assert!(summary.rolled_back);
    assert_eq!(summary.rows_written, 0);
    assert_eq!(summary.errors.len(), 1);
    assert_eq!(summary.errors[0].line, 3);
    assert_eq!(summary.errors[0].fields, ["9"]);
    // Emptying the table first was undone with the rest.
    assert_eq!(names(&connection).await, ["alpha", "NULL"]);
    connection.close().await;
}

#[tokio::test]
async fn stopping_keeps_the_rows_before_the_bad_one() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let file = CsvFile::new(
        "items.csv",
        b"id,name,score\n3,gamma,1\n1,dup,1\n4,delta,1\n",
    );
    let mut import = items_import(&connection, &file).await;
    import.on_error = OnError::Stop;

    let summary = run(&connection, import, None).await;
    assert!(summary.stopped);
    assert_eq!(summary.rows_written, 1);
    assert_eq!(names(&connection).await, ["alpha", "NULL", "gamma"]);
    connection.close().await;
}

#[tokio::test]
async fn continuing_skips_bad_rows_across_batches() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let mut text = String::from("id,name,score\n");
    for id in 10..1210 {
        // Two bad rows: a duplicate key in the second batch, a short row in
        // the third.
        match id {
            700 => text.push_str("1,dup,1\n"),
            1100 => text.push_str("1100\n"),
            _ => text.push_str(&format!("{id},n{id},{id}.5\n")),
        }
    }
    let file = CsvFile::new("items.csv", text.as_bytes());
    let mut import = items_import(&connection, &file).await;
    import.on_error = OnError::Continue;

    let summary = run(&connection, import, None).await;
    assert_eq!(summary.rows_read, 1200);
    assert_eq!(summary.rows_written, 1198);
    let lines: Vec<u64> = summary.errors.iter().map(|error| error.line).collect();
    assert_eq!(lines, [692, 1092]);
    assert!(
        summary.errors[1].message.contains("1 field"),
        "{}",
        summary.errors[1].message
    );

    let count = connection
        .run_query("SELECT count(*) FROM items")
        .await
        .expect("count");
    assert_eq!(count.rows[0][0].as_deref(), Some("1200"));

    let rejected = rejected_csv(
        &["id".into(), "name".into(), "score".into()],
        &summary.errors,
        b',',
    )
    .expect("rejected rows");
    assert_eq!(rejected, "id,name,score\n1,dup,1\n1100\n");
    connection.close().await;
}

#[tokio::test]
async fn a_check_writes_nothing_and_finds_the_bad_rows() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let file = CsvFile::new(
        "items.csv",
        b"id,name,score\n3,gamma,1\n1,dup,1\n4,delta,1\n5,late,1\n",
    );
    let import = items_import(&connection, &file).await;

    let summary = run(&connection, import, Some(3)).await;
    assert!(summary.checked);
    assert_eq!(summary.rows_read, 3, "a check stops at its limit");
    assert_eq!(summary.rows_written, 2);
    assert_eq!(summary.errors.len(), 1);
    assert!(
        summary.summary().contains("1 row would fail"),
        "{}",
        summary.summary()
    );
    assert_eq!(names(&connection).await, ["alpha", "NULL"]);
    connection.close().await;
}

#[tokio::test]
async fn duplicate_keys_can_be_skipped_or_updated() {
    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let file = CsvFile::new("items.csv", b"id,name,score\n1,changed,9\n3,gamma,1\n");

    let mut import = items_import(&connection, &file).await;
    import.on_conflict = OnConflict::Skip;
    let summary = run(&connection, import, None).await;
    assert_eq!(summary.rows_written, 1);
    assert_eq!(summary.rows_skipped, 1);
    assert_eq!(names(&connection).await, ["alpha", "NULL", "gamma"]);

    let mut import = items_import(&connection, &file).await;
    import.on_conflict = OnConflict::Update;
    assert!(import.problems().is_empty(), "{:?}", import.problems());
    let summary = run(&connection, import, None).await;
    assert_eq!(summary.rows_written, 2);
    assert_eq!(names(&connection).await, ["changed", "NULL", "gamma"]);
    connection.close().await;
}

#[tokio::test]
async fn a_new_table_is_created_from_a_compressed_file() {
    use std::io::Write as _;

    let database = TempDatabase::new().await;
    let connection = shared(&database).await;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(b"code;city;since\n007;Oslo;2024-01-02\n012;Bergen;2023-05-06\n")
        .expect("compress");
    let file = CsvFile::new("cities.csv.gz", &encoder.finish().expect("compress"));

    let sniffed = crate::db::import::delimited::sniff(&file.path).expect("sniff");
    assert_eq!(sniffed.options.delimiter, b';');
    let sample =
        crate::db::import::delimited::sample(&file.path, &sniffed.options, 100).expect("sample");
    let columns: Vec<(TargetColumn, Source)> = sample
        .headers
        .iter()
        .enumerate()
        .map(|(field, header)| {
            let inferred = crate::db::import::infer::infer(
                Engine::Sqlite,
                sample.rows.iter().map(|row| row.fields[field].as_str()),
            );
            (
                TargetColumn::new_column(header, &inferred.type_name, field == 0),
                Source::Field(field),
            )
        })
        .collect();
    // Leading zeros keep the code text.
    assert_eq!(columns[0].0.type_name, "TEXT");
    assert_eq!(columns[2].0.type_name, "DATE");

    let import = TableImport {
        path: file.path.clone(),
        csv: sniffed.options,
        values: ValueOptions::default(),
        table: TargetTable {
            schema: None,
            name: "cities".into(),
            create: true,
        },
        columns,
        on_error: OnError::Rollback,
        on_conflict: OnConflict::Fail,
        empty_first: false,
    };

    // A check creates the table inside its transaction, so it is gone after.
    let summary = run(&connection, import.clone(), Some(100)).await;
    assert_eq!(summary.rows_written, 2);
    assert!(connection.run_query("SELECT * FROM cities").await.is_err());

    let summary = run(&connection, import, None).await;
    assert_eq!(summary.rows_written, 2);
    let codes = connection
        .run_query("SELECT code FROM cities ORDER BY code")
        .await
        .expect("read");
    assert_eq!(codes.rows[0][0].as_deref(), Some("007"));
    connection.close().await;
}

#[tokio::test]
async fn a_read_only_connection_refuses_an_import() {
    let database = TempDatabase::new().await;
    let connection = open_with(&database, SafetyMode::ReadOnly).await;
    let file = CsvFile::new("items.csv", b"id,name,score\n3,gamma,1\n");
    let import = items_import(&connection, &file).await;
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let error = connection
        .import_table(import, None, sender)
        .await
        .expect_err("read-only");
    assert!(error.to_string().contains("read-only"), "{error}");
    connection.close().await;
}
