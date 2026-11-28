use crate::execution::ResultBuilder;
use anyhow::{Context, Result, anyhow, bail, ensure};
use pq_sys::{
    ConnStatusType::*, ExecStatusType::*, PGTransactionStatusType::*, PostgresPollingStatusType::*,
    *,
};
use serde_json::{Value, json};
use std::ffi::{CStr, CString, c_char, c_void};
use std::io;
use std::net::ToSocketAddrs;
use std::ptr::null;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const SCHEMA_FILTER: &str = "n.nspname <> 'information_schema' AND left(n.nspname, 3) <> 'pg_' AND has_schema_privilege(n.oid, 'USAGE')";
const RELATION_FILTER: &str = "c.relkind IN ('r', 'p', 'v', 'm') AND (has_table_privilege(c.oid, 'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER') OR has_any_column_privilege(c.oid, 'SELECT,INSERT,UPDATE,REFERENCES'))";

fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .with_context(|| format!("Missing {key}"))
}

fn text(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

fn redact(error: anyhow::Error, password: Option<&str>) -> anyhow::Error {
    if let Some(password) = password.filter(|p| !p.is_empty()) {
        anyhow!(error.to_string().replace(password, "[redacted]"))
    } else {
        error
    }
}

fn cancelled(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Acquire)
}

fn deadline_left(deadline: Instant, message: &str) -> Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    ensure!(!left.is_zero(), "{message}");
    Ok(left)
}

fn wait_socket(fd: i32, events: i16, duration: Duration) -> Result<bool> {
    ensure!(fd >= 0, "PostgreSQL connection lost");
    let mut pollfd = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut pollfd, 1, duration.as_millis().max(1) as i32) };
    if rc < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    }
    Ok(rc > 0)
}

// libpq can block resolving a hostname even with its asynchronous connect API.
// Resolve on a separate thread, preserving the host name for TLS and .pgpass.
fn resolve_hosts(
    host: &str,
    port: u16,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<(String, String)> {
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Ok((host.to_owned(), host.to_owned()));
    }
    if !host.contains(',') && (host.starts_with('/') || host.starts_with('@') || host.is_empty()) {
        return Ok((host.to_owned(), String::new()));
    }
    let host = host.to_owned();
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new().spawn(move || {
        let mut names = Vec::new();
        let mut addresses = Vec::new();
        let mut last_error = None;
        for name in host.split(',') {
            if name.is_empty() || name.starts_with('/') || name.starts_with('@') {
                names.push(name);
                addresses.push(String::new());
                continue;
            }
            match (name, port).to_socket_addrs() {
                Ok(resolved) => {
                    for address in resolved {
                        names.push(name);
                        addresses.push(match &address {
                            std::net::SocketAddr::V6(address) if address.scope_id() != 0 => {
                                format!("{}%{}", address.ip(), address.scope_id())
                            }
                            _ => address.ip().to_string(),
                        });
                    }
                }
                Err(error) => last_error = Some(format!("Could not resolve host {name}: {error}")),
            }
        }
        let result = if names.is_empty() {
            Err(anyhow!(last_error.unwrap_or_else(|| {
                "No PostgreSQL host addresses found".into()
            })))
        } else {
            Ok((names.join(","), addresses.join(",")))
        };
        let _ = tx.send(result);
    })?;
    loop {
        ensure!(!cancelled(cancel), "Cancelled");
        let left = deadline_left(deadline, "PostgreSQL connection timed out")?;
        match rx.recv_timeout(left.min(POLL_INTERVAL)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                bail!("Host resolution stopped unexpectedly")
            }
        }
    }
}

unsafe extern "C" fn ignore_notice(_: *mut c_void, _: *const c_char) {}

pub struct Pg {
    conn: *mut PGconn,
}

impl Drop for Pg {
    fn drop(&mut self) {
        self.disconnect();
    }
}

struct PgResult(*mut PGresult);

impl Drop for PgResult {
    fn drop(&mut self) {
        unsafe { PQclear(self.0) };
    }
}

impl PgResult {
    fn error(&self) -> anyhow::Error {
        let code = text(unsafe { PQresultErrorField(self.0, PG_DIAG_SQLSTATE as i32) });
        let message = text(unsafe { PQresultErrorMessage(self.0) });
        let message = message.trim();
        if !code.is_empty() {
            anyhow!("{code}: {message}")
        } else if !message.is_empty() {
            anyhow!("{message}")
        } else {
            anyhow!("Unexpected PostgreSQL result status {:?}", self.status())
        }
    }

    fn status(&self) -> ExecStatusType {
        unsafe { PQresultStatus(self.0) }
    }

    fn rows(&self) -> i32 {
        unsafe { PQntuples(self.0) }
    }

    fn columns(&self) -> i32 {
        unsafe { PQnfields(self.0) }
    }

    fn field(&self, row: i32, col: i32) -> Option<&[u8]> {
        unsafe {
            if PQgetisnull(self.0, row, col) != 0 {
                None
            } else {
                Some(std::slice::from_raw_parts(
                    PQgetvalue(self.0, row, col).cast(),
                    PQgetlength(self.0, row, col) as usize,
                ))
            }
        }
    }

    fn collect(&self, result: &mut ResultBuilder) -> Result<()> {
        if !result.has_columns() {
            result.set_columns(
                (0..self.columns())
                    .map(|col| text(unsafe { PQfname(self.0, col) }))
                    .collect(),
            );
        }
        for row in 0..self.rows() {
            if !result.wants_row() {
                result.add_row(Vec::new());
                continue;
            }
            let budget = result.budget();
            let mut truncated = false;
            result.try_add_row((0..self.columns()).map(|col| {
                Ok(self.field(row, col).map(|value| {
                    if unsafe { PQftype(self.0, col) } == 17 {
                        "[binary]".into()
                    } else if value.len() > budget {
                        truncated = true;
                        "[value too large to display]".into()
                    } else {
                        String::from_utf8_lossy(value).into_owned()
                    }
                }))
            }))?;
            if truncated {
                result.truncate();
            }
        }
        Ok(())
    }
}

struct CancelHandle(*mut PGcancelConn);

impl Drop for CancelHandle {
    fn drop(&mut self) {
        unsafe { PQcancelFinish(self.0) };
    }
}

impl Pg {
    pub fn connect(profile: &Value, password: Option<&str>, cancel: &AtomicBool) -> Result<Self> {
        Self::connect_inner(profile, password, cancel).map_err(|error| redact(error, password))
    }

    fn connect_inner(profile: &Value, password: Option<&str>, cancel: &AtomicBool) -> Result<Self> {
        ensure!(!cancelled(cancel), "Cancelled");
        let deadline = Instant::now() + TIMEOUT;
        let port = u16::try_from(profile["port"].as_u64().unwrap_or(5432))?;
        let (hosts, addresses) = resolve_hosts(required(profile, "host")?, port, deadline, cancel)?;
        let port = port.to_string();
        let mut params = vec![
            (c"host", hosts.as_str()),
            (c"hostaddr", addresses.as_str()),
            (c"port", port.as_str()),
            (c"dbname", required(profile, "database")?),
            (c"user", required(profile, "user")?),
            (
                c"sslmode",
                profile["sslmode"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("verify-full"),
            ),
            (c"client_encoding", "UTF8"),
            (c"connect_timeout", "5"),
        ];
        if let Some(root) = profile["sslrootcert"].as_str().filter(|s| !s.is_empty()) {
            params.push((c"sslrootcert", root));
        }
        if let Some(password) = password.filter(|s| !s.is_empty()) {
            params.push((c"password", password));
        }
        let keys: Vec<_> = params
            .iter()
            .map(|(k, _)| k.as_ptr())
            .chain([null()])
            .collect();
        let strings = params
            .iter()
            .map(|(_, v)| CString::new(*v))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let values: Vec<_> = strings.iter().map(|v| v.as_ptr()).chain([null()]).collect();
        let conn = unsafe { PQconnectStartParams(keys.as_ptr(), values.as_ptr(), 0) };
        ensure!(!conn.is_null(), "Could not allocate PostgreSQL connection");
        let pg = Self { conn };
        ensure!(
            unsafe { PQstatus(conn) } != CONNECTION_BAD,
            "{}",
            pg.error()
        );
        // The initial poll must wait for writability after PQconnectStartParams.
        let mut status = PGRES_POLLING_WRITING;
        loop {
            ensure!(!cancelled(cancel), "Cancelled");
            let left = deadline_left(deadline, "PostgreSQL connection timed out")?;
            let ready = match status {
                PGRES_POLLING_OK => break,
                PGRES_POLLING_FAILED => return Err(pg.error()),
                PGRES_POLLING_READING => wait_socket(
                    unsafe { PQsocket(conn) },
                    libc::POLLIN,
                    left.min(POLL_INTERVAL),
                )?,
                PGRES_POLLING_WRITING => wait_socket(
                    unsafe { PQsocket(conn) },
                    libc::POLLOUT,
                    left.min(POLL_INTERVAL),
                )?,
                PGRES_POLLING_ACTIVE => true,
            };
            if ready {
                status = unsafe { PQconnectPoll(conn) };
            }
        }
        ensure!(unsafe { PQsetnonblocking(conn, 1) } == 0, "{}", pg.error());
        unsafe { PQsetNoticeProcessor(conn, Some(ignore_notice), std::ptr::null_mut()) };
        Ok(pg)
    }

    fn error(&self) -> anyhow::Error {
        if !self.conn.is_null() {
            let message = text(unsafe { PQerrorMessage(self.conn) });
            if !message.trim().is_empty() {
                return anyhow!("{}", message.trim());
            }
        }
        anyhow!("PostgreSQL connection lost")
    }

    fn disconnect(&mut self) {
        if !self.conn.is_null() {
            unsafe { PQfinish(self.conn) };
            self.conn = std::ptr::null_mut();
        }
    }

    pub fn state(&self) -> &'static str {
        if self.conn.is_null() || unsafe { PQstatus(self.conn) } != CONNECTION_OK {
            return "disconnected";
        }
        match unsafe { PQtransactionStatus(self.conn) } {
            PQTRANS_IDLE => "idle",
            PQTRANS_ACTIVE => "running",
            PQTRANS_INTRANS => "in transaction",
            PQTRANS_INERROR => "failed transaction",
            PQTRANS_UNKNOWN => "disconnected",
        }
    }

    fn cancel_query(&self) -> Result<()> {
        let ptr = unsafe { PQcancelCreate(self.conn) };
        ensure!(
            !ptr.is_null(),
            "Could not allocate PostgreSQL cancellation handle"
        );
        let handle = CancelHandle(ptr);
        let deadline = Instant::now() + TIMEOUT;
        let error = || {
            anyhow!(
                "PostgreSQL cancellation failed: {}",
                text(unsafe { PQcancelErrorMessage(handle.0) }).trim()
            )
        };
        if unsafe { PQcancelStart(handle.0) } != 1 {
            return Err(error());
        }
        let mut status = PGRES_POLLING_WRITING;
        loop {
            let left = deadline_left(deadline, "PostgreSQL cancellation timed out")?;
            let ready = match status {
                PGRES_POLLING_OK => return Ok(()),
                PGRES_POLLING_FAILED => return Err(error()),
                PGRES_POLLING_READING => wait_socket(
                    unsafe { PQcancelSocket(handle.0) },
                    libc::POLLIN,
                    left.min(POLL_INTERVAL),
                )?,
                PGRES_POLLING_WRITING => wait_socket(
                    unsafe { PQcancelSocket(handle.0) },
                    libc::POLLOUT,
                    left.min(POLL_INTERVAL),
                )?,
                PGRES_POLLING_ACTIVE => true,
            };
            if ready {
                status = unsafe { PQcancelPoll(handle.0) };
            }
        }
    }

    fn flush(&self, cancel: &AtomicBool) -> Result<()> {
        loop {
            match unsafe { PQflush(self.conn) } {
                0 => return Ok(()),
                1 => {
                    // A partially sent query cannot be cancelled reliably.
                    ensure!(
                        !cancelled(cancel),
                        "Cancelled while sending SQL; session disconnected"
                    );
                    wait_socket(
                        unsafe { PQsocket(self.conn) },
                        libc::POLLOUT | libc::POLLIN,
                        POLL_INTERVAL,
                    )?;
                    if unsafe { PQconsumeInput(self.conn) } != 1 {
                        return Err(self.error());
                    }
                }
                _ => return Err(self.error()),
            }
        }
    }

    fn next_result(
        &self,
        cancel: &AtomicBool,
        cancel_deadline: &mut Option<Instant>,
    ) -> Result<Option<PgResult>> {
        while unsafe { PQisBusy(self.conn) } != 0 {
            if cancelled(cancel) && cancel_deadline.is_none() {
                // Finish the cancellation handshake before this worker may start another query.
                self.cancel_query()?;
                *cancel_deadline = Some(Instant::now() + TIMEOUT);
            }
            let interval = if let Some(deadline) = *cancel_deadline {
                deadline_left(deadline, "PostgreSQL did not finish after cancellation")?
                    .min(POLL_INTERVAL)
            } else {
                POLL_INTERVAL
            };
            wait_socket(unsafe { PQsocket(self.conn) }, libc::POLLIN, interval)?;
            if unsafe { PQconsumeInput(self.conn) } != 1 {
                return Err(self.error());
            }
        }
        let res = unsafe { PQgetResult(self.conn) };
        Ok(if res.is_null() {
            None
        } else {
            Some(PgResult(res))
        })
    }

    pub fn execute(
        &mut self,
        sql: &str,
        cancel: &AtomicBool,
        result: &mut ResultBuilder,
    ) -> Result<(String, Option<u64>)> {
        ensure!(
            self.state() != "disconnected",
            "Session disconnected; reconnect before running SQL"
        );
        ensure!(!cancelled(cancel), "Cancelled");
        let query = CString::new(sql).context("SQL contains a NUL character")?;
        let outcome = self.execute_stream(&query, cancel, result);
        match outcome {
            Ok((command, count, error)) => {
                if unsafe { PQstatus(self.conn) } != CONNECTION_OK {
                    let error = error.unwrap_or_else(|| self.error());
                    self.disconnect();
                    return Err(error);
                }
                let encoding = unsafe { PQparameterStatus(self.conn, c"client_encoding".as_ptr()) };
                if encoding.is_null() || unsafe { CStr::from_ptr(encoding) } != c"UTF8" {
                    self.disconnect();
                    return Err(error.unwrap_or_else(|| {
                        anyhow!("Client encoding changed from UTF8; reconnect to continue.")
                    }));
                }
                if let Some(error) = error {
                    Err(error)
                } else {
                    Ok((command, count))
                }
            }
            Err(error) => {
                self.disconnect();
                Err(error)
            }
        }
    }

    fn execute_stream(
        &self,
        sql: &CStr,
        cancel: &AtomicBool,
        result: &mut ResultBuilder,
    ) -> Result<(String, Option<u64>, Option<anyhow::Error>)> {
        if unsafe { PQsendQuery(self.conn, sql.as_ptr()) } != 1
            || unsafe { PQsetSingleRowMode(self.conn) } != 1
        {
            return Err(self.error());
        }
        self.flush(cancel)?;
        let mut cancel_deadline = None;
        let mut command = String::new();
        let mut count = None;
        let mut error = None;
        while let Some(res) = self.next_result(cancel, &mut cancel_deadline)? {
            let status = res.status();
            match status {
                PGRES_SINGLE_TUPLE | PGRES_TUPLES_OK => res.collect(result)?,
                PGRES_COMMAND_OK | PGRES_EMPTY_QUERY => (),
                PGRES_COPY_IN | PGRES_COPY_OUT | PGRES_COPY_BOTH => {
                    bail!(
                        "Interactive COPY is unsupported. The session was disconnected to exit the COPY protocol."
                    );
                }
                PGRES_FATAL_ERROR | PGRES_NONFATAL_ERROR => error = Some(res.error()),
                _ => return Err(res.error()),
            }
            if matches!(status, PGRES_COMMAND_OK | PGRES_TUPLES_OK) {
                command = text(unsafe { PQcmdStatus(res.0) });
                count = text(unsafe { PQcmdTuples(res.0) }).parse().ok();
            }
        }
        Ok((command, count, error))
    }

    fn query_params(&self, query: &str, parameters: &[&str]) -> Result<PgResult> {
        let query = CString::new(query)?;
        let parameters = parameters
            .iter()
            .map(|p| CString::new(*p))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let pointers: Vec<_> = parameters.iter().map(|p| p.as_ptr()).collect();
        let res = unsafe {
            PQexecParams(
                self.conn,
                query.as_ptr(),
                pointers.len() as i32,
                null(),
                pointers.as_ptr(),
                null(),
                null(),
                0,
            )
        };
        if res.is_null() {
            return Err(self.error());
        }
        let res = PgResult(res);
        if !matches!(res.status(), PGRES_TUPLES_OK | PGRES_COMMAND_OK) {
            return Err(res.error());
        }
        Ok(res)
    }

    fn json_rows(&self, query: &str, parameters: &[&str]) -> Result<Vec<Value>> {
        let res = self.query_params(
            &format!("SELECT row_to_json(item) FROM ({query}) AS item"),
            parameters,
        )?;
        (0..res.rows())
            .map(|row| {
                let bytes = res.field(row, 0).context("Missing catalog row")?;
                Ok(serde_json::from_slice(bytes)?)
            })
            .collect()
    }

    fn quote_identifier(&self, identifier: &str) -> Result<String> {
        ensure!(
            !identifier.as_bytes().contains(&0),
            "Identifier contains a NUL character"
        );
        let ptr =
            unsafe { PQescapeIdentifier(self.conn, identifier.as_ptr().cast(), identifier.len()) };
        if ptr.is_null() {
            return Err(self.error());
        }
        let result = text(ptr);
        unsafe { PQfreemem(ptr.cast()) };
        Ok(result)
    }
}

fn relations() -> String {
    format!(
        "FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE {SCHEMA_FILTER} AND {RELATION_FILTER}"
    )
}

fn relation(pg: &Pg, schema: &str, name: &str) -> Result<String> {
    let res = pg.query_params(
        &format!(
            "SELECT c.oid {} AND n.nspname = $1 AND c.relname = $2",
            relations()
        ),
        &[schema, name],
    )?;
    ensure!(
        res.rows() != 0,
        "Object not found or not accessible in the PostgreSQL catalog"
    );
    Ok(std::str::from_utf8(res.field(0, 0).context("Missing catalog object OID")?)?.to_owned())
}

fn describe(pg: &Pg, oid: &str) -> Result<Value> {
    let columns = pg.json_rows(
        r#"
        SELECT a.attname AS name, format_type(a.atttypid, a.atttypmod) AS type,
               NOT (a.attnotnull OR (t.typtype = 'd' AND t.typnotnull)) AS nullable,
               pg_get_expr(d.adbin, d.adrelid) AS "default"
        FROM pg_catalog.pg_attribute a
        JOIN pg_catalog.pg_type t ON t.oid = a.atttypid
        LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
        WHERE a.attrelid = $1::oid AND a.attnum > 0 AND NOT a.attisdropped
        ORDER BY a.attnum
    "#,
        &[oid],
    )?;
    let mut keys = pg.json_rows(r#"
        SELECT c.conname AS name,
               CASE c.contype WHEN 'p' THEN 'primary' WHEN 'f' THEN 'foreign' END AS kind,
               ARRAY(SELECT a.attname::text
                     FROM unnest(c.conkey) WITH ORDINALITY AS k(attnum, pos)
                     JOIN pg_catalog.pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum
                     ORDER BY k.pos) AS columns,
               n.nspname AS "targetSchema", r.relname AS "targetTable",
               ARRAY(SELECT a.attname::text
                     FROM unnest(c.confkey) WITH ORDINALITY AS k(attnum, pos)
                     JOIN pg_catalog.pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.attnum
                     ORDER BY k.pos) AS "targetColumns"
        FROM pg_catalog.pg_constraint c
        LEFT JOIN pg_catalog.pg_class r ON r.oid = c.confrelid
        LEFT JOIN pg_catalog.pg_namespace n ON n.oid = r.relnamespace
        WHERE c.conrelid = $1::oid AND c.contype IN ('p', 'f')
        ORDER BY c.contype DESC, c.conname
    "#, &[oid])?;
    for key in &mut keys {
        if key["kind"] == "primary" {
            let key = key.as_object_mut().context("Invalid key metadata")?;
            key.remove("targetSchema");
            key.remove("targetTable");
            key.remove("targetColumns");
        }
    }
    let indexes = pg.json_rows(r#"
        SELECT r.relname AS name, i.indisunique AS "unique",
               ARRAY(SELECT COALESCE(a.attname::text, pg_get_indexdef(i.indexrelid, k.pos::int, true))
                     FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, pos)
                     LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                     ORDER BY k.pos) AS columns,
               pg_get_indexdef(i.indexrelid) AS definition
        FROM pg_catalog.pg_index i
        JOIN pg_catalog.pg_class r ON r.oid = i.indexrelid
        WHERE i.indrelid = $1::oid
        ORDER BY r.relname
    "#, &[oid])?;
    Ok(json!({"columns": columns, "keys": keys, "indexes": indexes}))
}

pub fn catalog(op: &str, profile: &Value, password: Option<&str>, args: &Value) -> Result<Value> {
    catalog_inner(op, profile, password, args).map_err(|error| redact(error, password))
}

fn catalog_inner(op: &str, profile: &Value, password: Option<&str>, args: &Value) -> Result<Value> {
    let start = Instant::now();
    let cancel = AtomicBool::new(false);
    let mut pg = Pg::connect_inner(profile, password, &cancel)?;
    pg.query_params("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY", &[])?;
    match op {
        "schemas" => {
            let res = pg.query_params(&format!("SELECT n.nspname FROM pg_catalog.pg_namespace n WHERE {SCHEMA_FILTER} ORDER BY array_position(current_schemas(false), n.nspname) NULLS LAST, n.nspname"), &[])?;
            let schemas = (0..res.rows())
                .map(|row| {
                    Ok(Value::String(
                        std::str::from_utf8(res.field(row, 0).context("Missing schema name")?)?
                            .to_owned(),
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(Value::Array(schemas))
        }
        "objects" => {
            let schema = required(args, "schema")?;
            let rows = pg.json_rows(
                &format!(
                    r#"
                SELECT n.nspname AS schema, c.relname AS name,
                       CASE c.relkind WHEN 'r' THEN 'table' WHEN 'p' THEN 'partitioned table'
                            WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' END AS kind
                {} AND n.nspname = $1 ORDER BY c.relname
            "#,
                    relations()
                ),
                &[schema],
            )?;
            Ok(Value::Array(rows))
        }
        "describe" => {
            let oid = relation(&pg, required(args, "schema")?, required(args, "name")?)?;
            describe(&pg, &oid)
        }
        "preview" => {
            let schema = required(args, "schema")?;
            let name = required(args, "name")?;
            relation(&pg, schema, name)?;
            let query = format!(
                "SELECT * FROM {}.{} LIMIT 100",
                pg.quote_identifier(schema)?,
                pg.quote_identifier(name)?
            );
            let mut result = ResultBuilder::new(1, 1024 * 1024);
            let (_, count) = pg.execute(&query, &cancel, &mut result)?;
            Ok(result.finish(
                "SELECT",
                count,
                (start.elapsed().as_secs_f64() * 1000.0).round(),
                None,
            ))
        }
        _ => bail!("Unknown catalog operation"),
    }
}

pub fn test(profile: &Value, password: Option<&str>) -> Result<()> {
    Pg::connect(profile, password, &AtomicBool::new(false))?;
    Ok(())
}
