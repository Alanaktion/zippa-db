//! Reading a delimited text file (CSV, TSV, …) for a table import.
//!
//! The file goes through the dump import's [`reader`](super::reader), so a
//! `.csv.gz`, `.bz2`, or `.zst` reads the same as a plain one, then through a
//! decoder for its text encoding, then through the `csv` crate, which handles
//! quoting, doubled quotes, and newlines inside a quoted field.
//!
//! Two ways in: [`sample`] reads a bounded head of the file for the dialog's
//! preview, mapping, and type inference, and never the whole file; [`open`]
//! streams every record for the run itself.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use anyhow::{Context as _, Result};

use super::reader::{self, Compression};

/// How much of the file is looked at to guess its delimiter, encoding, and
/// header.
const SNIFF_BYTES: usize = 64 * 1024;

/// The text encodings a file can be read in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Encoding {
    /// UTF-8, with or without a byte-order mark; a UTF-16 mark is honoured
    /// too, since it cannot be anything else.
    #[default]
    Utf8,
    /// What Excel saves "CSV" in on a Western-European Windows machine.
    Windows1252,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    pub const ALL: [Encoding; 4] = [
        Encoding::Utf8,
        Encoding::Windows1252,
        Encoding::Utf16Le,
        Encoding::Utf16Be,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Windows1252 => "Windows-1252 (Latin-1)",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
        }
    }

    fn codec(self) -> Option<&'static encoding_rs::Encoding> {
        match self {
            // `None` sniffs a byte-order mark and otherwise passes the bytes
            // through untouched, so invalid UTF-8 reaches the CSV reader and
            // is reported with its line rather than quietly replaced.
            Encoding::Utf8 => None,
            Encoding::Windows1252 => Some(encoding_rs::WINDOWS_1252),
            Encoding::Utf16Le => Some(encoding_rs::UTF_16LE),
            Encoding::Utf16Be => Some(encoding_rs::UTF_16BE),
        }
    }
}

/// The field separators offered by the dialog and tried by the sniffer.
pub const DELIMITERS: [(u8, &str); 4] = [
    (b',', "Comma"),
    (b';', "Semicolon"),
    (b'\t', "Tab"),
    (b'|', "Pipe"),
];

/// How to read the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CsvOptions {
    pub delimiter: u8,
    pub quote: u8,
    /// Whether the first record names the columns rather than holding data.
    pub has_header: bool,
    pub encoding: Encoding,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            delimiter: b',',
            quote: b'"',
            has_header: true,
            encoding: Encoding::Utf8,
        }
    }
}

impl CsvOptions {
    fn builder(&self) -> csv::ReaderBuilder {
        let mut builder = csv::ReaderBuilder::new();
        builder
            .delimiter(self.delimiter)
            .quote(self.quote)
            // Headers are read by hand, so a header row is a record like any
            // other and its line number counts the same way.
            .has_headers(false)
            // A ragged row is reported against its line, not refused by the
            // reader for the whole file.
            .flexible(true);
        builder
    }
}

/// One record of the file, with the line it starts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub line: u64,
    pub fields: Vec<String>,
}

/// The head of a file, as the dialog shows it.
#[derive(Debug, Clone, Default)]
pub struct Sample {
    /// The header row's names, or `column_1`, `column_2`, … for a file
    /// without one. As wide as the widest record sampled.
    pub headers: Vec<String>,
    /// The first records after the header.
    pub rows: Vec<Record>,
    /// Whether the file goes on past the sample.
    pub truncated: bool,
    /// Records in the sample whose field count differs from the header's.
    pub ragged: usize,
    /// Size of the file on disk.
    pub total_bytes: u64,
    /// Decoded bytes the sampled rows took, for the estimate.
    pub sampled_bytes: u64,
    /// Decoded bytes per byte on disk, as far as the sample shows: 1 for a
    /// plain file, more for a compressed one.
    pub expansion: f64,
    pub compression: Compression,
}

impl Sample {
    /// About how many data rows the whole file holds, from the sample's
    /// bytes per row. Exact when the sample read the whole file.
    pub fn estimated_rows(&self) -> u64 {
        if !self.truncated || self.rows.is_empty() || self.sampled_bytes == 0 {
            return self.rows.len() as u64;
        }
        let per_row = self.sampled_bytes as f64 / self.rows.len() as f64;
        (self.total_bytes as f64 * self.expansion / per_row).round() as u64
    }
}

/// What a first look at a file suggests reading it with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sniffed {
    pub options: CsvOptions,
    pub compression: Compression,
    pub total_bytes: u64,
}

/// Guess `path`'s encoding, delimiter, and whether it has a header.
pub fn sniff(path: &Path) -> Result<Sniffed> {
    let mut opened = reader::open(path)?;
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    (&mut opened.reader)
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut head)
        .with_context(|| format!("could not read {}", path.display()))?;
    let full = head.len() < SNIFF_BYTES;

    let encoding = guess_encoding(&head, full);
    let text = decode(&head, encoding);
    // A cut-off last line would look ragged to every candidate alike, so only
    // whole lines are compared.
    let text = if full {
        text.as_str()
    } else {
        text.rsplit_once('\n')
            .map_or(text.as_str(), |(whole, _)| whole)
    };

    let extension = path
        .to_string_lossy()
        .to_ascii_lowercase()
        .trim_end_matches(".gz")
        .trim_end_matches(".bz2")
        .trim_end_matches(".zst")
        .rsplit('.')
        .next()
        .map(str::to_string);
    let delimiter = guess_delimiter(text, extension.as_deref());
    let mut options = CsvOptions {
        delimiter,
        encoding,
        ..CsvOptions::default()
    };
    options.has_header = guess_header(text, &options);

    Ok(Sniffed {
        options,
        compression: opened.compression,
        total_bytes: opened.total_bytes,
    })
}

/// Read `path`'s header and up to `max_rows` records after it.
pub fn sample(path: &Path, options: &CsvOptions, max_rows: usize) -> Result<Sample> {
    let opened = open(path, options)?;
    let mut sample = Sample {
        total_bytes: opened.total_bytes,
        compression: opened.compression,
        ..Sample::default()
    };
    let consumed = opened.consumed.clone();
    let mut records = opened.records;

    if options.has_header {
        match records.next() {
            Some(record) => sample.headers = record?.fields,
            None => return Ok(sample),
        }
    }
    let header_bytes = records.byte_position();

    let mut sampled_end = header_bytes;
    loop {
        let Some(record) = records.next() else {
            break;
        };
        let record = record?;
        if sample.rows.len() == max_rows {
            sample.truncated = true;
            break;
        }
        sample.rows.push(record);
        sampled_end = records.byte_position();
    }
    sample.sampled_bytes = sampled_end.saturating_sub(header_bytes);
    let on_disk = consumed.load(std::sync::atomic::Ordering::Relaxed);
    sample.expansion = if sample.compression == Compression::None || on_disk == 0 {
        1.0
    } else {
        (sampled_end as f64 / on_disk as f64).max(1.0)
    };

    let widest = sample
        .rows
        .iter()
        .map(|row| row.fields.len())
        .max()
        .unwrap_or(0);
    if options.has_header {
        sample.headers = header_names(&sample.headers);
        sample.ragged = sample
            .rows
            .iter()
            .filter(|row| row.fields.len() != sample.headers.len())
            .count();
    } else {
        sample.headers = (1..=widest).map(|n| format!("column_{n}")).collect();
        let usual = usual_width(&sample.rows);
        sample.ragged = sample
            .rows
            .iter()
            .filter(|row| row.fields.len() != usual)
            .count();
    }
    Ok(sample)
}

/// A file opened for the run: its records, streamed, and how far through
/// the file on disk the reading is.
pub struct Opened {
    pub records: Records,
    pub total_bytes: u64,
    pub compression: Compression,
    pub consumed: Arc<AtomicU64>,
}

/// Every record of a file, in order, as they are read.
pub struct Records {
    reader: csv::Reader<Box<dyn Read + Send>>,
    record: csv::ByteRecord,
}

impl Records {
    /// How many decoded bytes the records read so far took.
    fn byte_position(&self) -> u64 {
        self.reader.position().byte()
    }
}

impl Iterator for Records {
    type Item = Result<Record>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.reader.read_byte_record(&mut self.record) {
            Ok(false) => None,
            Ok(true) => {
                let line = self.record.position().map_or(0, |position| position.line());
                let mut fields = Vec::with_capacity(self.record.len());
                for (index, field) in self.record.iter().enumerate() {
                    match std::str::from_utf8(field) {
                        Ok(text) => fields.push(text.to_string()),
                        Err(_) => {
                            return Some(Err(anyhow::anyhow!(
                                "line {line}, field {} is not valid UTF-8; pick the file's encoding \
                                 (Windows-1252 is common for spreadsheets)",
                                index + 1
                            )));
                        }
                    }
                }
                Some(Ok(Record { line, fields }))
            }
            Err(error) => Some(Err(read_error(error))),
        }
    }
}

/// Open `path` to read every record with `options`.
pub fn open(path: &Path, options: &CsvOptions) -> Result<Opened> {
    let opened = reader::open(path)?;
    let decoded: Box<dyn Read + Send> = Box::new(
        encoding_rs_io::DecodeReaderBytesBuilder::new()
            .encoding(options.encoding.codec())
            .bom_override(true)
            .build(opened.reader),
    );
    Ok(Opened {
        records: Records {
            reader: options.builder().from_reader(decoded),
            record: csv::ByteRecord::new(),
        },
        total_bytes: opened.total_bytes,
        compression: opened.compression,
        consumed: opened.consumed,
    })
}

fn read_error(error: csv::Error) -> anyhow::Error {
    match error.position() {
        Some(position) => anyhow::anyhow!("line {}: {}", position.line(), error),
        None => anyhow::anyhow!("{error}"),
    }
}

/// Header names made usable as column names: trimmed, never empty, and
/// never twice the same (`name`, `name_2`).
pub fn header_names(raw: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::with_capacity(raw.len());
    for (index, name) in raw.iter().enumerate() {
        let base = match name.trim() {
            "" => format!("column_{}", index + 1),
            trimmed => trimmed.to_string(),
        };
        let mut candidate = base.clone();
        let mut suffix = 2;
        while names
            .iter()
            .any(|taken| taken.eq_ignore_ascii_case(&candidate))
        {
            candidate = format!("{base}_{suffix}");
            suffix += 1;
        }
        names.push(candidate);
    }
    names
}

/// The field count most rows have.
fn usual_width(rows: &[Record]) -> usize {
    let mut counts = std::collections::HashMap::<usize, usize>::new();
    for row in rows {
        *counts.entry(row.fields.len()).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by_key(|(width, count)| (*count, *width))
        .map_or(0, |(width, _)| width)
}

/// UTF-8 unless a byte-order mark says otherwise, or the head does not
/// decode as UTF-8 — in which case it is most likely a Windows code page.
fn guess_encoding(head: &[u8], full: bool) -> Encoding {
    if head.starts_with(&[0xff, 0xfe]) {
        return Encoding::Utf16Le;
    }
    if head.starts_with(&[0xfe, 0xff]) {
        return Encoding::Utf16Be;
    }
    match std::str::from_utf8(head) {
        Ok(_) => Encoding::Utf8,
        // A multi-byte character cut by the end of the sniffed head is not
        // a reason to doubt the rest.
        Err(error) if !full && error.error_len().is_none() => Encoding::Utf8,
        Err(_) => Encoding::Windows1252,
    }
}

fn decode(head: &[u8], encoding: Encoding) -> String {
    match encoding.codec() {
        Some(codec) => codec.decode(head).0.into_owned(),
        None => {
            let head = head.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(head);
            String::from_utf8_lossy(head).into_owned()
        }
    }
}

/// The candidate that splits the head's lines most consistently into more
/// than one field. A `.tsv` file leans to tab when it is a tie.
fn guess_delimiter(text: &str, extension: Option<&str>) -> u8 {
    let preferred = match extension {
        Some("tsv" | "tab") => b'\t',
        _ => b',',
    };
    let mut best: Option<(u8, (usize, usize, bool))> = None;
    for (delimiter, _) in DELIMITERS {
        let options = CsvOptions {
            delimiter,
            ..CsvOptions::default()
        };
        let widths: Vec<usize> = options
            .builder()
            .from_reader(text.as_bytes())
            .records()
            .take(100)
            .filter_map(Result::ok)
            .map(|record| record.len())
            .collect();
        if widths.is_empty() {
            continue;
        }
        let mut counts = std::collections::HashMap::<usize, usize>::new();
        for width in &widths {
            *counts.entry(*width).or_default() += 1;
        }
        let Some((&width, &agreeing)) = counts
            .iter()
            .max_by_key(|(width, count)| (**count, **width))
        else {
            continue;
        };
        if width < 2 {
            continue;
        }
        // Rows that agree first, then the wider split, then the preferred one.
        let score = (agreeing, width, delimiter == preferred);
        if best.is_none_or(|(_, current)| score > current) {
            best = Some((delimiter, score));
        }
    }
    best.map_or(preferred, |(delimiter, _)| delimiter)
}

/// Whether the first record reads as names rather than data: it holds no
/// number or date while a later row does in the same column, or every field
/// in it is non-empty, distinct text.
fn guess_header(text: &str, options: &CsvOptions) -> bool {
    let rows: Vec<Vec<String>> = options
        .builder()
        .from_reader(text.as_bytes())
        .records()
        .take(50)
        .filter_map(Result::ok)
        .map(|record| record.iter().map(str::to_string).collect())
        .collect();
    let Some((first, rest)) = rows.split_first() else {
        return true;
    };
    if first.iter().any(|field| looks_like_data(field)) {
        return false;
    }
    if first.iter().any(|field| field.trim().is_empty()) {
        // A blank in the first row is common in data and rare in names, but
        // a lone file of text columns still most likely has names.
        return rest.is_empty();
    }
    let mut seen = std::collections::HashSet::new();
    first
        .iter()
        .all(|field| seen.insert(field.trim().to_ascii_lowercase()))
}

/// A number, a date, or a boolean: something a column name is not.
fn looks_like_data(field: &str) -> bool {
    let field = field.trim();
    !field.is_empty()
        && (field.parse::<f64>().is_ok()
            || super::infer::is_date(field)
            || super::infer::is_timestamp(field).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str, bytes: &[u8]) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("zippa-csv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("could not create the scratch directory");
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("could not write the scratch file");
        (dir, path)
    }

    #[test]
    fn the_delimiter_is_the_one_that_splits_lines_alike() {
        assert_eq!(guess_delimiter("a,b,c\n1,2,3\n", None), b',');
        assert_eq!(guess_delimiter("a;b;c\n1,5;2;3\n", None), b';');
        assert_eq!(guess_delimiter("a\tb\n1\t2\n", None), b'\t');
        assert_eq!(guess_delimiter("a|b\n1|2\n", None), b'|');
        // A comma inside quotes does not split a field.
        assert_eq!(
            guess_delimiter("name;note\n\"Smith, J\";x\n\"Doe, A\";y\n", None),
            b';'
        );
        // Nothing splits: the extension decides.
        assert_eq!(guess_delimiter("one\ntwo\n", Some("tsv")), b'\t');
        assert_eq!(guess_delimiter("one\ntwo\n", None), b',');
    }

    #[test]
    fn a_header_is_text_above_data() {
        let options = CsvOptions::default();
        assert!(guess_header("id,name\n1,Ann\n", &options));
        assert!(!guess_header("1,Ann\n2,Bob\n", &options));
        assert!(!guess_header("2024-01-02,Ann\n", &options));
        // Two text rows: the first reads as names.
        assert!(guess_header("name,city\nAnn,Oslo\n", &options));
        // A repeated name is data, not a header.
        assert!(!guess_header("x,x\nAnn,Oslo\n", &options));
    }

    #[test]
    fn encoding_follows_the_mark_or_the_bytes() {
        assert_eq!(guess_encoding(b"abc", true), Encoding::Utf8);
        assert_eq!(
            guess_encoding(&[0xff, 0xfe, b'a', 0], true),
            Encoding::Utf16Le
        );
        assert_eq!(
            guess_encoding(&[b'c', b'a', b'f', 0xe9], true),
            Encoding::Windows1252
        );
        // A character cut by the end of the head is not held against it.
        assert_eq!(guess_encoding(&[b'a', 0xc3], false), Encoding::Utf8);
    }

    #[test]
    fn header_names_are_never_blank_or_repeated() {
        let raw = ["id", " ", "Name", "name", "name"].map(str::to_string);
        assert_eq!(
            header_names(&raw),
            ["id", "column_2", "Name", "name_2", "name_3"]
        );
    }

    #[test]
    fn a_sample_reads_quotes_newlines_and_a_bom() {
        let (dir, path) = scratch(
            "people.csv",
            "\u{feff}id,note\n1,\"two\nlines\"\n2,\"say \"\"hi\"\"\"\n3,x,extra\n".as_bytes(),
        );
        let sniffed = sniff(&path).expect("sniff");
        assert_eq!(sniffed.options.delimiter, b',');
        assert!(sniffed.options.has_header);

        let sample = sample(&path, &sniffed.options, 10).expect("sample");
        assert_eq!(sample.headers, ["id", "note"]);
        assert_eq!(sample.rows.len(), 3);
        assert_eq!(sample.rows[0].fields, ["1", "two\nlines"]);
        assert_eq!(sample.rows[1].line, 4);
        assert_eq!(sample.rows[1].fields, ["2", "say \"hi\""]);
        assert_eq!(sample.ragged, 1);
        assert!(!sample.truncated);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_sample_stops_at_its_limit_and_estimates_the_rest() {
        let mut text = String::from("n\n");
        for n in 0..1000 {
            text.push_str(&format!("{n:04}\n"));
        }
        let (dir, path) = scratch("numbers.csv", text.as_bytes());
        let sample = sample(&path, &CsvOptions::default(), 10).expect("sample");
        assert_eq!(sample.rows.len(), 10);
        assert!(sample.truncated);
        let estimate = sample.estimated_rows();
        assert!((500..2000).contains(&estimate), "{estimate}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn windows_1252_is_decoded_and_bad_utf8_is_named() {
        let (dir, path) = scratch("latin.csv", &[b'n', b'\n', b'c', b'a', b'f', 0xe9, b'\n']);
        let sniffed = sniff(&path).expect("sniff");
        assert_eq!(sniffed.options.encoding, Encoding::Windows1252);
        let sample = sample(&path, &sniffed.options, 10).expect("sample");
        assert_eq!(sample.rows[0].fields, ["café"]);

        let utf8 = CsvOptions::default();
        let error = super::sample(&path, &utf8, 10).expect_err("not UTF-8");
        assert!(error.to_string().contains("line 2"), "{error}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_headerless_file_names_its_columns_by_position() {
        let (dir, path) = scratch("bare.csv", b"1,Ann\n2,Bob,x\n");
        let options = CsvOptions {
            has_header: false,
            ..CsvOptions::default()
        };
        let sample = sample(&path, &options, 10).expect("sample");
        assert_eq!(sample.headers, ["column_1", "column_2", "column_3"]);
        assert_eq!(sample.rows.len(), 2);
        assert_eq!(sample.ragged, 1);
        std::fs::remove_dir_all(dir).ok();
    }
}
