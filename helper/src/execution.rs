use crate::{postgres::Pg, sqlite::Sqlite};
use anyhow::{Result, anyhow, bail};
use rusqlite::ffi::sqlite3_complete;
use serde_json::{Value, json};
use std::{
    ffi::{CString, c_char, c_int, c_void},
    ops::Range,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

const MAX_ROWS: usize = 500;
const MAX_STATEMENT_BYTES: usize = 1024 * 1024;
const MAX_RUN_BYTES: usize = 8 * MAX_STATEMENT_BYTES;
const CELL_TRUNCATED: &str = "[value too large to display]";

fn sqlite_ignored(mut text: &str) -> bool {
    loop {
        text = text.trim_start_matches(|c: char| c.is_whitespace() || c == ';');
        if let Some(comment) = text.strip_prefix("--") {
            text = comment.find('\n').map_or("", |end| &comment[end..]);
        } else if let Some(comment) = text.strip_prefix("/*") {
            text = comment.find("*/").map_or("", |end| &comment[end + 2..]);
        } else {
            return text.is_empty();
        }
    }
}

fn sqlite_spans(sql: &str) -> Result<Vec<Range<usize>>> {
    let mut buffer = CString::new(sql)?.into_bytes_with_nul();
    let mut spans = Vec::new();
    let mut start = 0;
    for (index, _) in sql.match_indices(';') {
        let end = index + 1;
        let saved = buffer[end];
        buffer[end] = 0;
        // The buffer is NUL-terminated at this candidate delimiter.
        let complete = unsafe { sqlite3_complete(buffer.as_ptr().add(start).cast()) != 0 };
        buffer[end] = saved;
        if complete {
            let text = &sql[start..end];
            if !sqlite_ignored(text) {
                spans.push((end - text.trim_start().len())..end);
            }
            start = end;
        }
    }
    let tail = &sql[start..];
    if !sqlite_ignored(tail) {
        spans.push((sql.len() - tail.trim_start().len())..sql.trim_end().len());
    }
    Ok(spans)
}

// libpg_query redirects process stderr while parsing and splitting. Serialize
// calls across workers so they cannot race while restoring the descriptor.
static PG_PARSER: Mutex<()> = Mutex::new(());

fn pg_gap_spans(sql: &str, start: usize, end: usize, spans: &mut Vec<Range<usize>>) {
    let fragment = &sql[start..end];
    let Ok(tokens) = pg_query::scan_tokens(fragment) else {
        if !fragment.trim().is_empty() {
            spans.push(start..end);
        }
        return;
    };
    let mut first = None;
    for token in tokens {
        let from = token.start as usize;
        let to = token.end as usize;
        let text = &fragment[from..to];
        if text == ";" {
            if let Some(begin) = first.take() {
                spans.push(begin..start + to);
            }
        } else if !text.starts_with("--") && !text.starts_with("/*") && first.is_none() {
            first = Some(start + from);
        }
    }
    if let Some(begin) = first {
        spans.push(begin..start + fragment.trim_end().len());
    }
}

// The Rust crate discards the native error cursor. Recover it from the scanner
// when an unterminated token prevents it from returning any statement slices.
#[repr(C)]
struct PgScanError {
    message: *mut c_char,
    funcname: *mut c_char,
    filename: *mut c_char,
    lineno: c_int,
    cursorpos: c_int,
    context: *mut c_char,
}

#[repr(C)]
struct PgScanResult {
    tokens: *mut c_void,
    n_tokens: c_int,
    error: *mut PgScanError,
}

unsafe extern "C" {
    fn pg_query_scan_tokens(input: *const c_char) -> PgScanResult;
    fn pg_query_free_scan_tokens_result(result: PgScanResult);
}

fn pg_error_cursor(sql: &str) -> Option<usize> {
    let input = CString::new(sql).ok()?;
    // PgQueryError.cursorpos is a one-based character index, not a byte index.
    let position = unsafe {
        let result = pg_query_scan_tokens(input.as_ptr());
        let position = result.error.as_ref().map(|err| err.cursorpos);
        pg_query_free_scan_tokens_result(result);
        position
    }?;
    if position <= 0 {
        return None;
    }
    Some(
        sql.char_indices()
            .nth(position as usize - 1)
            .map_or(sql.len(), |(i, _)| i),
    )
}

fn pg_spans(sql: &str) -> Vec<Range<usize>> {
    let (parts, fallback) = match pg_query::split_with_parser(sql) {
        Ok(parts) => (parts, false),
        Err(_) => match pg_query::split_with_scanner(sql) {
            Ok(parts) => (parts, true),
            Err(_) => {
                let mut boundary = 0;
                if let Some(index) = pg_error_cursor(sql) {
                    if let Ok(tokens) = pg_query::scan_tokens(&sql[..index]) {
                        for token in tokens {
                            if &sql[token.start as usize..token.end as usize] == ";" {
                                boundary = token.end as usize;
                            }
                        }
                    }
                }
                let mut spans = if boundary == 0 {
                    Vec::new()
                } else {
                    pg_spans(&sql[..boundary])
                };
                spans.push(boundary..sql.len());
                return spans;
            }
        },
    };
    let mut spans = Vec::new();
    let mut previous = 0;
    for part in parts {
        let start = part.as_ptr() as usize - sql.as_ptr() as usize;
        let mut end = start + part.len();
        if fallback && previous < start {
            // The scanner splitter can skip invalid statements without keywords.
            // Preserve those statements so execution stops on their syntax error.
            pg_gap_spans(sql, previous, start, &mut spans);
        }
        let delimiter = sql.len() - sql[end..].trim_start().len();
        if sql.as_bytes().get(delimiter) == Some(&b';') {
            end = delimiter + 1;
        }
        if start < end {
            spans.push(start..end);
        }
        previous = end;
    }
    if fallback && previous < sql.len() {
        pg_gap_spans(sql, previous, sql.len(), &mut spans);
    }
    spans
}

fn statements<'a>(sql: &'a str, pg: bool, mode: &str, caret: usize) -> Result<Vec<&'a str>> {
    if sql.contains('\0') {
        bail!("SQL contains a NUL character");
    }
    let spans = if pg {
        let _guard = PG_PARSER.lock().unwrap_or_else(|err| err.into_inner());
        pg_spans(sql)
    } else {
        sqlite_spans(sql)?
    };
    match mode {
        "script" | "selection" => Ok(spans.into_iter().map(|span| &sql[span]).collect()),
        "caret" => {
            // JS sends a Unicode code-point offset. Native parsers return bytes.
            let caret = sql.char_indices().nth(caret).map_or(sql.len(), |(i, _)| i);
            let mut previous = None;
            for span in spans {
                if caret < span.end {
                    let chosen = if caret < span.start && sql.as_bytes().get(caret) == Some(&b';') {
                        previous.unwrap_or(span)
                    } else {
                        span
                    };
                    return Ok(vec![&sql[chosen]]);
                }
                previous = Some(span);
            }
            Ok(previous.into_iter().map(|span| &sql[span]).collect())
        }
        _ => bail!("Unknown run mode"),
    }
}

// Match the original conservative ASCII-escaped JSON accounting without
// serializing an additional copy of each cell.
pub(crate) fn string_size(text: &str) -> usize {
    2 + text
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            '\0'..='\u{1f}' | '\u{7f}'..='\u{ffff}' => 6,
            '\u{10000}'..='\u{10ffff}' => 12,
            _ => 1,
        })
        .sum::<usize>()
}

pub struct ResultBuilder {
    statement: usize,
    budget: usize,
    used: usize,
    columns: Vec<Value>,
    rows: Vec<Value>,
    row_count: u64,
    truncated: bool,
    has_columns: bool,
    accept_rows: bool,
}

impl ResultBuilder {
    pub fn new(statement: usize, budget: usize) -> Self {
        Self {
            statement,
            budget: budget.min(MAX_STATEMENT_BYTES),
            used: 0,
            columns: Vec::new(),
            rows: Vec::new(),
            row_count: 0,
            truncated: false,
            has_columns: false,
            accept_rows: true,
        }
    }

    pub fn set_columns(&mut self, columns: Vec<String>) {
        self.has_columns = true;
        let size = 4
            + columns.len().saturating_sub(1)
            + columns.iter().map(|name| string_size(name)).sum::<usize>();
        if size > self.budget {
            self.truncate();
            self.accept_rows = false;
            return;
        }
        self.columns = columns.into_iter().map(Value::String).collect();
        self.used = size;
    }

    pub fn budget(&self) -> usize {
        self.budget
    }

    pub fn remaining(&self) -> usize {
        self.budget - self.used
    }

    pub fn wants_row(&self) -> bool {
        self.accept_rows
            && !self.columns.is_empty()
            && self.rows.len() < MAX_ROWS
            && self.remaining() > 0
    }

    pub fn has_columns(&self) -> bool {
        self.has_columns
    }

    pub fn truncate(&mut self) {
        self.truncated = true;
    }

    pub fn discard_row(&mut self) {
        self.row_count += 1;
        self.truncated = true;
        self.accept_rows = false;
    }

    pub fn add_row(&mut self, values: Vec<Option<String>>) {
        self.try_add_row(values.into_iter().map(Ok))
            .expect("infallible row");
    }

    pub fn try_add_row(
        &mut self,
        values: impl IntoIterator<Item = Result<Option<String>>>,
    ) -> Result<()> {
        if !self.wants_row() {
            self.discard_row();
            return Ok(());
        }
        self.row_count += 1;
        let mut row = Vec::with_capacity(self.columns.len());
        let mut size = 2 + usize::from(!self.rows.is_empty());
        for value in values {
            let mut value = value?;
            let mut cell_size = value.as_ref().map_or(4, |text| string_size(text));
            if cell_size > self.budget {
                self.truncate();
                value = Some(CELL_TRUNCATED.to_owned());
                cell_size = string_size(CELL_TRUNCATED);
            }
            size += cell_size + usize::from(!row.is_empty());
            if size > self.remaining() {
                self.truncate();
                // Never skip ahead to smaller rows after the first one that
                // does not fit.
                self.accept_rows = false;
                return Ok(());
            }
            row.push(value.map_or(Value::Null, Value::String));
        }
        self.used += size;
        self.rows.push(Value::Array(row));
        Ok(())
    }

    pub fn finish(
        self,
        command: &str,
        count: Option<u64>,
        elapsed_ms: f64,
        error: Option<String>,
    ) -> Value {
        let count = count.or_else(|| self.has_columns.then_some(self.row_count));
        let mut result = Value::Object(
            [
                ("statement".to_owned(), Value::from(self.statement)),
                ("columns".to_owned(), Value::Array(self.columns)),
                ("rows".to_owned(), Value::Array(self.rows)),
                (
                    "rowCount".to_owned(),
                    count.map_or(Value::Null, Value::from),
                ),
                ("truncated".to_owned(), Value::Bool(self.truncated)),
                ("elapsedMs".to_owned(), Value::from(elapsed_ms)),
                ("command".to_owned(), Value::from(command)),
            ]
            .into_iter()
            .collect(),
        );
        if let Some(error) = error {
            result["error"] = Value::String(error);
        }
        result
    }
}

enum Connection {
    Pg(Pg),
    Sqlite(Sqlite),
}

impl Connection {
    fn state(&self) -> &'static str {
        match self {
            Self::Pg(conn) => conn.state(),
            Self::Sqlite(conn) => conn.state(),
        }
    }

    fn execute(
        &mut self,
        sql: &str,
        cancel: &AtomicBool,
        result: &mut ResultBuilder,
    ) -> Result<(String, Option<u64>)> {
        match self {
            Self::Pg(conn) => conn.execute(sql, cancel, result),
            Self::Sqlite(conn) => conn.execute(sql, cancel, result),
        }
    }
}

pub struct Session {
    profile: Value,
    password: Option<String>,
    connection: Option<Connection>,
    disconnected: bool,
}

impl Session {
    pub fn new(profile: Value, password: Option<String>) -> Self {
        Self {
            profile,
            password,
            connection: None,
            disconnected: false,
        }
    }

    pub fn state(&self) -> &'static str {
        if self.disconnected {
            "disconnected"
        } else {
            self.connection.as_ref().map_or("idle", Connection::state)
        }
    }

    fn connect(&mut self, cancel: &AtomicBool) -> Result<&mut Connection> {
        if self.connection.is_none() {
            let connected = if self.profile["engine"] == "postgresql" {
                Pg::connect(&self.profile, self.password.as_deref(), cancel).map(Connection::Pg)
            } else {
                Sqlite::connect(&self.profile, false).map(Connection::Sqlite)
            };
            match connected {
                Ok(conn) => self.connection = Some(conn),
                Err(error) => {
                    self.disconnected = true;
                    return Err(error);
                }
            }
        }
        Ok(self.connection.as_mut().expect("connection established"))
    }

    fn error_text(&self, error: &anyhow::Error) -> String {
        let mut message = error.to_string().trim().to_owned();
        if let Some(password) = self.password.as_deref().filter(|p| !p.is_empty()) {
            message = message.replace(password, "[redacted]");
        }
        if let Some((end, _)) = message.char_indices().nth(16_384) {
            message.truncate(end);
            message.push_str(" [message truncated]");
        }
        message
    }

    pub fn run(
        &mut self,
        sql: &str,
        mode: &str,
        caret: usize,
        cancel: &AtomicBool,
        mut emit: impl FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        if self.state() == "disconnected" {
            bail!("Session disconnected; reconnect before running SQL");
        }
        let started = Instant::now();
        let statements = if cancel.load(Ordering::Acquire) {
            Err(anyhow!("Cancelled"))
        } else {
            statements(sql, self.profile["engine"] == "postgresql", mode, caret)
        };
        let statements = match statements {
            Ok(statements) => statements,
            Err(error) => {
                emit(ResultBuilder::new(1, MAX_RUN_BYTES).finish(
                    "",
                    None,
                    elapsed_ms(started),
                    Some(self.error_text(&error)),
                ))?;
                return Ok(json!({ "state": self.state() }));
            }
        };
        let mut remaining = MAX_RUN_BYTES;
        for (index, text) in statements.into_iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let started = Instant::now();
            let mut result = ResultBuilder::new(index + 1, remaining);
            let executed = self.connect(cancel).and_then(|connection| {
                if cancel.load(Ordering::Acquire) {
                    bail!("Cancelled");
                }
                connection.execute(text, cancel, &mut result)
            });
            let (command, count, error) = match executed {
                Ok((command, count)) => (command, count, None),
                Err(error) => (String::new(), None, Some(self.error_text(&error))),
            };
            if self.state() == "disconnected" {
                self.disconnected = true;
                self.connection = None;
            }
            remaining -= result.used;
            let failed = error.is_some();
            emit(result.finish(&command, count, elapsed_ms(started), error))?;
            if failed || self.disconnected {
                break;
            }
        }
        Ok(json!({ "state": self.state() }))
    }
}

fn elapsed_ms(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 100_000.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trimmed<'a>(sql: &'a str, pg: bool, mode: &str, caret: usize) -> Vec<&'a str> {
        statements(sql, pg, mode, caret)
            .unwrap()
            .into_iter()
            .map(str::trim)
            .collect()
    }

    #[test]
    fn caret_uses_unicode_and_statement_boundaries() {
        let sql = "SELECT '🍋;x';   SELECT 42; SELECT 3";
        let offset = |byte| sql[..byte].chars().count();
        for pg in [false, true] {
            let delimiter = sql.find("';").unwrap() + 1;
            assert_eq!(
                trimmed(sql, pg, "caret", offset(delimiter)),
                ["SELECT '🍋;x';"]
            );
            assert_eq!(
                trimmed(sql, pg, "caret", offset(delimiter + 1)),
                ["SELECT 42;"]
            );
            assert_eq!(
                trimmed(sql, pg, "caret", offset(sql.find("42").unwrap())),
                ["SELECT 42;"]
            );
            assert_eq!(trimmed(sql, pg, "caret", usize::MAX), ["SELECT 3"]);
            assert!(
                statements(" \n -- comment; \n ;", pg, "selection", 0)
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn postgres_preserves_bad_statements() {
        let sql = "SELECT '🍋'; nonsense; SELECT 2;";
        assert_eq!(
            trimmed(sql, true, "script", 0),
            ["SELECT '🍋';", "nonsense;", "SELECT 2;"]
        );
        let sql = "SELECT '🍋'; SELECT 'unterminated";
        assert_eq!(
            trimmed(sql, true, "script", 0),
            ["SELECT '🍋';", "SELECT 'unterminated"]
        );
    }

    #[test]
    fn sqlite_preserves_trigger_body() {
        let trigger = "CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 1; SELECT 2; END;";
        let sql = format!("{trigger} SELECT 3");
        assert_eq!(trimmed(&sql, false, "script", 0), [trigger, "SELECT 3"]);
    }

    #[test]
    fn results_keep_order_and_count_discarded_rows() {
        let mut result = ResultBuilder::new(1, MAX_STATEMENT_BYTES);
        result.set_columns(vec!["a".into(), "a".into()]);
        for _ in 0..MAX_ROWS {
            result.add_row(vec![None, Some(String::new())]);
        }
        assert!(!result.wants_row());
        result.add_row(Vec::new());
        let finished = result.finish("SELECT", None, 0.0, None);
        assert_eq!(finished["columns"], json!(["a", "a"]));
        assert_eq!(finished["rows"].as_array().unwrap().len(), MAX_ROWS);
        assert_eq!(finished["rows"][0], json!([null, ""]));
        assert_eq!(finished["rowCount"], MAX_ROWS + 1);
        assert_eq!(finished["truncated"], true);
    }

    #[test]
    fn results_do_not_skip_a_row_that_exceeds_budget() {
        let mut result = ResultBuilder::new(1, 32);
        result.set_columns(vec!["n".into()]);
        result.add_row(vec![Some("🍋🍋".into())]);
        assert!(!result.wants_row());
        result.add_row(vec![Some("smaller".into())]);
        let finished = result.finish("SELECT", None, 0.0, None);
        assert_eq!(finished["rows"], json!([]));
        assert_eq!(finished["rowCount"], 2);
        assert_eq!(finished["truncated"], true);
    }
}
