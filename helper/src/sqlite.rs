use crate::execution::ResultBuilder;
use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, ffi, types::ValueRef};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const RELATIONS: &str = "SELECT name, type AS kind FROM main.sqlite_schema
    WHERE type IN ('table', 'view') AND lower(substr(name, 1, 7)) <> 'sqlite_'";

pub struct Sqlite {
    connection: Connection,
}

impl Sqlite {
    pub fn connect(profile: &Value, readonly: bool) -> Result<Self> {
        let path = Path::new(required_string(profile, "path")?);
        if !path.is_absolute() {
            bail!("SQLite database path must be absolute");
        }
        let flags = if readonly {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        };
        let connection =
            Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        Ok(Self { connection })
    }

    pub fn state(&self) -> &'static str {
        if self.connection.is_autocommit() {
            "idle"
        } else {
            "in transaction"
        }
    }

    pub fn execute(
        &mut self,
        sql: &str,
        cancel: &AtomicBool,
        result: &mut ResultBuilder,
    ) -> Result<(String, Option<u64>)> {
        if cancel.load(Ordering::Relaxed) {
            bail!("Cancelled");
        }
        let connection = &self.connection;
        let _progress = Progress::new(connection, cancel);
        let execution = execute_statement(connection, sql, result);
        match execution {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                if let Some(rusqlite::Error::SqliteFailure(code, _)) = error.downcast_ref() {
                    bail!("SQLite error code {}: {error}", code.extended_code);
                }
                Err(error)
            }
        }
    }
}

// The progress callback only borrows the cancellation flag while statements run
// synchronously. Deregister it before the borrowed flag can leave scope.
struct Progress<'a> {
    connection: &'a Connection,
    _cancel: &'a AtomicBool,
}

impl<'a> Progress<'a> {
    fn new(connection: &'a Connection, cancel: &'a AtomicBool) -> Self {
        unsafe {
            ffi::sqlite3_progress_handler(
                connection.handle(),
                1000,
                Some(check_cancel),
                (cancel as *const AtomicBool).cast_mut().cast(),
            );
        }
        Self {
            connection,
            _cancel: cancel,
        }
    }
}

impl Drop for Progress<'_> {
    fn drop(&mut self) {
        unsafe {
            ffi::sqlite3_progress_handler(self.connection.handle(), 0, None, std::ptr::null_mut());
        }
    }
}

unsafe extern "C" fn check_cancel(context: *mut c_void) -> std::ffi::c_int {
    let cancel = unsafe { &*context.cast::<AtomicBool>() };
    cancel.load(Ordering::Relaxed).into()
}

fn execute_statement(
    connection: &Connection,
    sql: &str,
    result: &mut ResultBuilder,
) -> Result<(String, Option<u64>)> {
    let mut statement = connection.prepare(sql)?;
    let mut has_columns = false;
    {
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if !has_columns {
                result.set_columns(
                    row.as_ref()
                        .column_names()
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                );
                has_columns = true;
            }
            add_row(row, result)?;
        }
    }
    if !has_columns && statement.column_count() > 0 {
        result.set_columns(
            statement
                .column_names()
                .into_iter()
                .map(str::to_owned)
                .collect(),
        );
    }
    let command = leading_command(sql);
    let count = match command.as_str() {
        "INSERT" | "UPDATE" | "DELETE" | "REPLACE" => Some(connection.changes()),
        _ => None,
    };
    Ok((command, count))
}

fn add_row(row: &Row<'_>, result: &mut ResultBuilder) -> Result<()> {
    let budget = result.budget();
    let mut truncated = false;
    let values = (0..row.as_ref().column_count()).map(|index| {
        Ok(match row.get_ref(index)? {
            ValueRef::Null => None,
            ValueRef::Integer(value) => Some(value.to_string()),
            ValueRef::Real(value) => Some(display_real(value)),
            ValueRef::Blob(bytes) => Some(format!("[binary: {} bytes]", bytes.len())),
            ValueRef::Text(bytes) => {
                if bytes.len() > budget {
                    truncated = true;
                    Some("[value too large to display]".to_owned())
                } else {
                    Some(std::str::from_utf8(bytes)?.to_owned())
                }
            }
        })
    });
    result.try_add_row(values)?;
    if truncated {
        result.truncate();
    }
    Ok(())
}

fn display_real(value: f64) -> String {
    let text = format!("{value:?}");
    if let Some((mantissa, exponent)) = text.split_once('e') {
        if let Ok(exponent) = exponent.parse::<i32>() {
            return format!("{mantissa}e{exponent:+03}");
        }
    }
    text
}

fn leading_command(mut sql: &str) -> String {
    loop {
        sql = sql.trim_start();
        if let Some(comment) = sql.strip_prefix("--") {
            sql = comment.split_once('\n').map_or("", |(_, rest)| rest);
        } else if let Some(comment) = sql.strip_prefix("/*") {
            sql = comment.split_once("*/").map_or("", |(_, rest)| rest);
        } else {
            break;
        }
    }
    sql[..sql.bytes().take_while(u8::is_ascii_alphabetic).count()].to_ascii_uppercase()
}

fn required_string<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Missing or invalid {key}"))
}

fn check_schema(schema: &str) -> Result<()> {
    if schema != "main" {
        bail!("Only the main database is available in the SQLite catalog");
    }
    Ok(())
}

fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn check_database(connection: &Connection) -> Result<()> {
    connection
        .query_row("SELECT 1 FROM main.sqlite_schema LIMIT 1", [], |row| {
            row.get::<_, i64>(0)
        })
        .optional()?;
    Ok(())
}

fn check_relation(connection: &Connection, name: &str) -> Result<()> {
    let found = connection
        .query_row(&format!("{RELATIONS} AND name = ?"), [name], |row| {
            row.get::<_, String>(0)
        })
        .optional()?;
    if found.is_none() {
        bail!("Object not found in the SQLite catalog");
    }
    Ok(())
}

fn objects(connection: &Connection, schema: &str) -> Result<Value> {
    let mut stmt = connection.prepare(&format!("{RELATIONS} ORDER BY name"))?;
    let objects = stmt.query_map([], |row| {
        Ok(json!({"name": row.get::<_, String>(0)?, "kind": row.get::<_, String>(1)?, "schema": schema}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Value::Array(objects))
}

struct Column {
    name: String,
    type_name: String,
    not_null: bool,
    default: Option<String>,
    primary: i64,
}

fn columns(connection: &Connection, name: &str) -> Result<Vec<Column>> {
    let mut stmt = connection.prepare("SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_xinfo(?, 'main') ORDER BY cid")?;
    let rows = stmt
        .query_map([name], |row| {
            Ok(Column {
                name: row.get(0)?,
                type_name: row.get(1)?,
                not_null: row.get(2)?,
                default: row.get(3)?,
                primary: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn primary_columns(columns: &[Column]) -> Vec<&Column> {
    let mut primary: Vec<_> = columns
        .iter()
        .filter(|column| column.primary != 0)
        .collect();
    primary.sort_by_key(|column| column.primary);
    primary
}

struct Index {
    name: String,
    unique: bool,
    origin: String,
}

fn indexes(connection: &Connection, name: &str) -> Result<Vec<Index>> {
    let mut stmt = connection.prepare(
        "SELECT name, \"unique\", origin FROM pragma_index_list(?, 'main') ORDER BY name",
    )?;
    let rows = stmt
        .query_map([name], |row| {
            Ok(Index {
                name: row.get(0)?,
                unique: row.get(1)?,
                origin: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn index_terms(definition: &str) -> Vec<&str> {
    let bytes = definition.as_bytes();
    let mut terms = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == quote {
                        i += 1;
                        if bytes.get(i) != Some(&quote) {
                            break;
                        }
                    }
                    i += 1;
                }
                continue;
            }
            b'[' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && &bytes[i..i + 2] != b"*/" {
                    i += 1;
                }
                i += 1;
            }
            b'(' => {
                if depth == 0 {
                    start = i + 1;
                }
                depth += 1;
            }
            b',' if depth == 1 => {
                terms.push(definition[start..i].trim());
                start = i + 1;
            }
            b')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    terms.push(definition[start..i].trim());
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    terms
}

fn describe_index(connection: &Connection, index: &Index) -> Result<Value> {
    let definition: Option<String> = connection
        .query_row(
            "SELECT sql FROM main.sqlite_schema WHERE type = 'index' AND name = ?",
            [&index.name],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let terms = definition.as_deref().map(index_terms).unwrap_or_default();
    let mut stmt = connection.prepare(
        "SELECT seqno, cid, name FROM pragma_index_xinfo(?, 'main') WHERE \"key\" ORDER BY seqno",
    )?;
    let mut rows = stmt.query([&index.name])?;
    let mut columns = Vec::new();
    while let Some(row) = rows.next()? {
        let column = match row.get::<_, i64>(1)? {
            -2 => terms
                .get(row.get::<_, usize>(0)?)
                .ok_or_else(|| anyhow!("Missing index expression in SQLite catalog"))?
                .to_string(),
            -1 => "rowid".to_owned(),
            _ => row.get(2)?,
        };
        columns.push(column);
    }
    Ok(
        json!({"name": index.name, "unique": index.unique, "columns": columns, "definition": definition}),
    )
}

struct ForeignColumn {
    target_table: String,
    from: String,
    to: Option<String>,
}

fn foreign_keys(connection: &Connection, schema: &str, name: &str) -> Result<Vec<Value>> {
    let mut stmt = connection.prepare("SELECT id, \"table\", \"from\", \"to\" FROM pragma_foreign_key_list(?, 'main') ORDER BY id, seq")?;
    let mut rows = stmt.query([name])?;
    let mut groups = BTreeMap::<i64, Vec<ForeignColumn>>::new();
    while let Some(row) = rows.next()? {
        groups.entry(row.get(0)?).or_default().push(ForeignColumn {
            target_table: row.get(1)?,
            from: row.get(2)?,
            to: row.get(3)?,
        });
    }
    let mut keys = Vec::new();
    for (key_id, columns) in groups {
        let target_table = &columns[0].target_table;
        let target_columns = if columns.iter().any(|row| row.to.is_none()) {
            self::columns(connection, target_table)?
        } else {
            Vec::new()
        };
        let target_primary = primary_columns(&target_columns);
        let targets: Vec<_> = columns
            .iter()
            .enumerate()
            .map(|(i, row)| {
                row.to
                    .as_deref()
                    .or_else(|| target_primary.get(i).map(|column| column.name.as_str()))
            })
            .collect();
        keys.push(json!({
            "name": format!("FOREIGN KEY {}", key_id + 1),
            "kind": "foreign",
            "columns": columns.iter().map(|row| &row.from).collect::<Vec<_>>(),
            "targetSchema": schema,
            "targetTable": target_table,
            "targetColumns": targets,
        }));
    }
    Ok(keys)
}

fn describe(connection: &Connection, schema: &str, name: &str) -> Result<Value> {
    connection.execute("BEGIN", [])?;
    check_relation(connection, name)?;
    let raw_columns = columns(connection, name)?;
    let primary = primary_columns(&raw_columns);
    let raw_indexes = indexes(connection, name)?;
    let primary_index = raw_indexes.iter().find(|index| index.origin == "pk");
    let rowid_column = if primary.len() == 1
        && primary[0].type_name.eq_ignore_ascii_case("INTEGER")
        && primary_index.is_none()
    {
        Some(primary[0].name.as_str())
    } else {
        None
    };
    let columns: Vec<_> = raw_columns
        .iter()
        .map(|column| {
            json!({
                "name": column.name,
                "type": column.type_name,
                "nullable": !column.not_null && Some(column.name.as_str()) != rowid_column,
                "default": column.default,
            })
        })
        .collect();
    let mut keys = Vec::new();
    if !primary.is_empty() {
        keys.push(json!({
            "name": primary_index.map_or("PRIMARY KEY", |index| index.name.as_str()),
            "kind": "primary",
            "columns": primary.iter().map(|column| &column.name).collect::<Vec<_>>(),
        }));
    }
    keys.extend(foreign_keys(connection, schema, name)?);
    let indexes = raw_indexes
        .iter()
        .map(|index| describe_index(connection, index))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"columns": columns, "keys": keys, "indexes": indexes}))
}

fn preview(connection: &Connection, schema: &str, name: &str, start: Instant) -> Result<Value> {
    connection.execute("BEGIN", [])?;
    check_relation(connection, name)?;
    let sql = format!(
        "SELECT * FROM {}.{} LIMIT 100",
        identifier(schema),
        identifier(name)
    );
    let mut result = ResultBuilder::new(1, 1024 * 1024);
    let (command, count) = execute_statement(connection, &sql, &mut result)?;
    Ok(result.finish(
        &command,
        count,
        (start.elapsed().as_secs_f64() * 1000.0).round(),
        None,
    ))
}

pub fn catalog(op: &str, profile: &Value, args: &Value) -> Result<Value> {
    let start = Instant::now();
    let database = Sqlite::connect(profile, true)?;
    let connection = &database.connection;
    if op == "schemas" {
        check_database(connection)?;
        return Ok(json!(["main"]));
    }
    let schema = required_string(args, "schema")?;
    check_schema(schema)?;
    match op {
        "objects" => objects(connection, schema),
        "describe" => describe(connection, schema, required_string(args, "name")?),
        "preview" => preview(connection, schema, required_string(args, "name")?, start),
        _ => bail!("Unknown SQLite catalog operation"),
    }
}

pub fn test(profile: &Value) -> Result<()> {
    check_database(&Sqlite::connect(profile, false)?.connection)
}
