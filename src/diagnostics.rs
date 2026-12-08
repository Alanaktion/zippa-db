//! Copy diagnostics: version, platform, and recent errors, safe to paste
//! into a bug report.
//!
//! What the text holds, and what it deliberately leaves out:
//!
//! * The app version (`CARGO_PKG_VERSION`) and the OS/architecture
//!   (`std::env::consts`) — compile-time constants, which cannot hold a
//!   secret.
//! * One line per recorded crash: when it happened and where it panicked.
//!   Both come from [`crash_log`]'s `crashes.log`, but only the two fields
//!   that are structured by construction: the timestamp is written by the
//!   clock, and the location is a source path with a line and column.
//!
//! The crash report's panic message and backtrace are left out on purpose.
//! The message is free-form text from a panic site, which could in
//! principle be formatted with user data — a connection string, SQL, a
//! file path — so including it would mean hoping the text is clean, which
//! issue #109 forbids. The full report stays available through the crash
//! dialog's "Copy report" on the next launch after a crash; this command
//! is for the general case, and it must never be the way a secret leaves
//! the machine.
//!
//! The metadata also survives the startup dialog clearing the log:
//! `report_crash` remembers the sanitized crashes first, so Copy
//! Diagnostics still lists them for the rest of the session.

use gpui_kit::actions;
use std::sync::Mutex;

actions!(zippa_db, [CopyDiagnostics]);

/// One recorded crash: when it happened, and where it panicked, if the
/// report said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Crash {
    pub(crate) at: String,
    pub(crate) location: Option<String>,
}

/// Crashes remembered after the startup dialog clears the log: the
/// dialog shows the report once and then forgets it, but Copy
/// Diagnostics should still list the crash for the rest of the session.
/// Only sanitized metadata is kept here — timestamp and source location,
/// never the panic message or backtrace.
static REMEMBERED: Mutex<Vec<Crash>> = Mutex::new(Vec::new());

/// Remember the sanitized crashes in `report`, replacing whatever was
/// remembered before. Call this before the report is cleared, so the
/// metadata survives it.
pub(crate) fn remember(report: &str) {
    let crashes = parse_crashes(report);
    *REMEMBERED.lock().unwrap_or_else(|error| error.into_inner()) = crashes;
}

fn remembered_crashes() -> Vec<Crash> {
    REMEMBERED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// Forget remembered crashes. Tests only: the store is process-wide, so
/// a test that remembers must not leak into the next one.
#[cfg(test)]
pub(crate) fn reset_remembered_for_test() {
    *REMEMBERED.lock().unwrap_or_else(|error| error.into_inner()) = Vec::new();
}

/// The diagnostics text: version, platform, recent crashes.
///
/// The crashes are the remembered ones plus whatever the log still
/// holds, deduplicated: the dialog remembers a report and then clears
/// the log, so until a button is clicked the same crashes are in both
/// places. When there is nothing to list, an unreadable log still says
/// so instead of claiming no crash happened.
pub(crate) fn collect() -> String {
    let mut crashes = remembered_crashes();
    let log_readable = match crate::crash_log::pending() {
        Ok(Some(report)) => {
            for crash in parse_crashes(&report) {
                if !crashes.contains(&crash) {
                    crashes.push(crash);
                }
            }
            true
        }
        Ok(None) => true,
        Err(_) => false,
    };
    let shown = if !crashes.is_empty() || !log_readable {
        Some(crashes.as_slice())
    } else {
        None
    };
    render(
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        shown,
    )
}

/// The text for the given version, platform, and crashes.
///
/// `crashes` is `None` when no crash log exists at all, and `Some(&[])`
/// when a log exists but nothing in it could be read as a crash — the two
/// are worth telling apart in the report.
fn render(version: &str, os: &str, arch: &str, crashes: Option<&[Crash]>) -> String {
    let mut text = format!("Zippa DB {version}\nOS: {os} ({arch})\n\nRecent errors:\n");
    match crashes {
        None => text.push_str("No crash recorded.\n"),
        Some([]) => text.push_str("Crash log present but no crashes could be read.\n"),
        Some(crashes) => {
            for Crash { at, location } in crashes {
                let location = location.as_deref().unwrap_or("location unknown");
                text.push_str(&format!("- {at}, {location}\n"));
            }
        }
    }
    text
}

/// Read the crashes out of a `crashes.log` report.
///
/// This mirrors the format [`crash_log::append`] writes: a header line,
/// one message line, an optional location line, then a backtrace, repeated
/// per crash. Only the header and the location line are read; the message
/// and the backtrace are skipped on purpose (see the module docs).
///
/// The read is positional — one message line is skipped after each header —
/// and a location is only taken when it has the shape of a source
/// location (`path.rs:line:col`). That shape check is what keeps a
/// multi-line panic message from smuggling its own text in: a continuation
/// line starting with `location: ` is ignored unless it reads as a source
/// path with a line and a column.
fn parse_crashes(report: &str) -> Vec<Crash> {
    #[derive(PartialEq, Eq)]
    enum State {
        AwaitingHeader,
        Message,
        Location,
        Rest,
    }

    let mut crashes = Vec::new();
    let mut current: Option<Crash> = None;
    let mut state = State::AwaitingHeader;
    for line in report.lines() {
        // A header starts a new crash whatever state the previous block
        // left behind — the backtrace runs until the next header, so the
        // check cannot live in one arm of the match below. The timestamp
        // has to have the shape `crash_log::append` writes: a panic
        // message is free-form text, so a multi-line message can contain
        // a line shaped like a header, and only the timestamp's shape
        // tells the two apart.
        if let Some(at) = line
            .strip_prefix("=== Zippa DB crashed at ")
            .and_then(|rest| rest.strip_suffix(" ==="))
            .filter(|at| is_crash_timestamp(at))
        {
            if let Some(crash) = current.take() {
                crashes.push(crash);
            }
            current = Some(Crash {
                at: at.to_owned(),
                location: None,
            });
            state = State::Message;
            continue;
        }
        match state {
            State::AwaitingHeader => {
                // Lines before the first header are not part of a crash.
            }
            State::Message => {
                // The one message line, whatever it holds.
                state = State::Location;
            }
            State::Location => {
                // Only a line shaped like a source location counts: a
                // `location: ` line that fails the shape check is not a
                // location at all — a continuation of a multi-line message,
                // say — so it is skipped and the real location may still
                // follow.
                if let Some(rest) = line.strip_prefix("location: ")
                    && is_source_location(rest)
                {
                    if let Some(crash) = current.as_mut() {
                        crash.location = Some(rest.to_owned());
                    }
                    state = State::Rest;
                }
                // Any other line is skipped the same way: a message
                // continuation, or the backtrace if the report has no
                // location line.
            }
            State::Rest => {
                // The backtrace: nothing here is read.
            }
        }
    }
    if let Some(crash) = current.take() {
        crashes.push(crash);
    }
    crashes
}

/// Whether `text` reads as a source location: a `.rs` path with a line
/// and a column, as [`std::panic::Location`] prints it.
fn is_source_location(text: &str) -> bool {
    let Some((path_line, col)) = text.rsplit_once(':') else {
        return false;
    };
    let Some((path, line)) = path_line.rsplit_once(':') else {
        return false;
    };
    path.ends_with(".rs")
        && !line.is_empty()
        && line.bytes().all(|byte| byte.is_ascii_digit())
        && !col.is_empty()
        && col.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether `text` has the shape of a timestamp [`crash_log::append`]
/// writes (`2026-12-07 10:15:22 +01:00`).
///
/// The shape is the whole check: a fake header smuggled in through a
/// multi-line panic message would have to carry a timestamp in this
/// exact shape, and a timestamp is all it could smuggle in.
fn is_crash_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 26
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b' '
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b' '
        && (bytes[20] == b'+' || bytes[20] == b'-')
        && bytes[23] == b':'
        && [
            0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18, 21, 22, 24, 25,
        ]
        .iter()
        .all(|&i| bytes[i].is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes the tests that go through `collect()`: the remembered
    /// crashes are process-wide, so two of them running at once could
    /// leak into each other.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn scratch_config_dir() -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("zippa-db-diagnostics-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("could not create the scratch directory");
        crate::db::store::set_config_dir_for_test(dir.clone());
        dir
    }

    const REPORT: &str = "\
=== Zippa DB crashed at 2026-12-07 10:15:22 +01:00 ===
message: index out of bounds: the len is 3 but the index is 7
location: src/ui/session/mod.rs:412:9
stack backtrace:
   0: zippa_db::ui::session::Session::render
   1: main

=== Zippa DB crashed at 2026-12-06 09:02:11 +01:00 ===
message: could not connect with password=hunter2
location: src/db/connection.rs:88:5
stack backtrace:
   0: zippa_db::db::connection::Connection::open
";

    #[test]
    fn render_includes_version_os_and_arch() {
        let text = render("9.9.9", "testos", "testarch", None);
        assert!(text.contains("Zippa DB 9.9.9"), "text was:\n{text}");
        assert!(text.contains("OS: testos (testarch)"), "text was:\n{text}");
        assert!(text.contains("No crash recorded."), "text was:\n{text}");
    }

    #[test]
    fn render_lists_crashes_with_time_and_location() {
        let crashes = parse_crashes(REPORT);
        assert_eq!(crashes.len(), 2, "report was:\n{REPORT}");
        let text = render("0.1.2", "macos", "aarch64", Some(&crashes));
        assert!(
            text.contains("2026-12-07 10:15:22 +01:00, src/ui/session/mod.rs:412:9"),
            "text was:\n{text}"
        );
        assert!(
            text.contains("2026-12-06 09:02:11 +01:00, src/db/connection.rs:88:5"),
            "text was:\n{text}"
        );
    }

    #[test]
    fn render_never_includes_the_panic_message() {
        // The message is the one free-form field in the report, so it is
        // the one place a secret could appear — and the reason it is left
        // out rather than redacted.
        let crashes = parse_crashes(REPORT);
        let text = render("0.1.2", "macos", "aarch64", Some(&crashes));
        assert!(!text.contains("hunter2"), "text was:\n{text}");
        assert!(!text.contains("index out of bounds"), "text was:\n{text}");
        assert!(!text.contains("stack backtrace"), "text was:\n{text}");
        assert!(!text.contains("Connection::open"), "text was:\n{text}");
    }

    #[test]
    fn parse_ignores_a_message_continuation_shaped_like_a_location() {
        let report = "\
=== Zippa DB crashed at 2026-12-07 10:15:22 +01:00 ===
message: first line
location: hunter2
location: src/ui/session/mod.rs:412:9
stack backtrace:
";
        let crashes = parse_crashes(report);
        assert_eq!(crashes.len(), 1);
        assert_eq!(
            crashes[0].location.as_deref(),
            Some("src/ui/session/mod.rs:412:9"),
            "parsed: {crashes:?}"
        );
        let text = render("0.1.2", "macos", "aarch64", Some(&crashes));
        assert!(!text.contains("hunter2"), "text was:\n{text}");
    }

    #[test]
    fn parse_rejects_a_fake_header_in_a_panic_message() {
        // A multi-line panic message can carry a line shaped like a crash
        // header; only the timestamp's shape tells it from a real one.
        let report = "\
=== Zippa DB crashed at 2026-12-07 10:15:22 +01:00 ===
message: first line
=== Zippa DB crashed at pwned ===
location: /etc/passwd
message: second line
location: src/ui/session/mod.rs:412:9
stack backtrace:
";
        let crashes = parse_crashes(report);
        assert_eq!(crashes.len(), 1, "parsed: {crashes:?}");
        assert_eq!(crashes[0].at, "2026-12-07 10:15:22 +01:00");
        assert_eq!(
            crashes[0].location.as_deref(),
            Some("src/ui/session/mod.rs:412:9"),
            "parsed: {crashes:?}"
        );
        let text = render("0.1.2", "macos", "aarch64", Some(&crashes));
        assert!(!text.contains("pwned"), "text was:\n{text}");
        assert!(!text.contains("/etc/passwd"), "text was:\n{text}");
    }

    #[test]
    fn crash_timestamps_need_the_writers_shape() {
        assert!(is_crash_timestamp("2026-12-07 10:15:22 +01:00"));
        assert!(is_crash_timestamp("2026-12-07 10:15:22 -05:30"));
        assert!(!is_crash_timestamp("pwned"));
        assert!(!is_crash_timestamp("2026-12-07 10:15:22"));
        assert!(!is_crash_timestamp("2026-12-07 10:15:22 +01:00 "));
    }

    #[test]
    fn remembered_crashes_survive_the_log_being_cleared() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        reset_remembered_for_test();
        let dir = scratch_config_dir();
        std::fs::write(dir.join("crashes.log"), REPORT).expect("could not write the crash log");
        let report = crate::crash_log::pending()
            .expect("read should succeed")
            .expect("the crash should be pending");
        remember(&report);
        crate::crash_log::clear();
        assert_eq!(
            crate::crash_log::pending().expect("read should succeed"),
            None
        );
        let text = collect();
        assert!(
            text.contains("2026-12-07 10:15:22 +01:00, src/ui/session/mod.rs:412:9"),
            "text was:\n{text}"
        );
        assert!(
            text.contains("2026-12-06 09:02:11 +01:00, src/db/connection.rs:88:5"),
            "text was:\n{text}"
        );
        reset_remembered_for_test();
    }

    #[test]
    fn collect_reports_an_unreadable_log() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        reset_remembered_for_test();
        let dir = scratch_config_dir();
        // A directory in place of the file: reading it fails whatever
        // user the test runs as, unlike a chmod-000 file under root.
        std::fs::create_dir(dir.join("crashes.log")).expect("could not create the crash log");
        let text = collect();
        assert!(
            text.contains("Crash log present but no crashes could be read."),
            "text was:\n{text}"
        );
        assert!(!text.contains("No crash recorded."), "text was:\n{text}");
        reset_remembered_for_test();
    }

    #[test]
    fn parse_reports_a_block_without_a_location() {
        let report = "\
=== Zippa DB crashed at 2026-12-07 10:15:22 +01:00 ===
message: something
stack backtrace:
";
        let crashes = parse_crashes(report);
        assert_eq!(crashes.len(), 1);
        assert_eq!(crashes[0].location, None);
        let text = render("0.1.2", "macos", "aarch64", Some(&crashes));
        assert!(
            text.contains("2026-12-07 10:15:22 +01:00, location unknown"),
            "text was:\n{text}"
        );
    }

    #[test]
    fn render_says_when_a_log_is_present_but_unreadable() {
        let text = render("0.1.2", "macos", "aarch64", Some(&[]));
        assert!(
            text.contains("Crash log present but no crashes could be read."),
            "text was:\n{text}"
        );
    }

    #[test]
    fn source_locations_need_a_rust_path_and_numbers() {
        assert!(is_source_location("src/ui/session/mod.rs:412:9"));
        assert!(is_source_location(
            "/home/runner/work/zippa-db/src/db/connection.rs:88:5"
        ));
        assert!(!is_source_location("src/ui/session/mod.rs:412"));
        assert!(!is_source_location("src/ui/session/mod.rs:412:x"));
        assert!(!is_source_location("src/ui/session/mod.rs"));
        assert!(!is_source_location("password=hunter2"));
        assert!(!is_source_location("src/lib.rs:1:2:3"));
    }
}
