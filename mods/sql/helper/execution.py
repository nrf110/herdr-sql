import json
import re
import select
import sqlite3
import threading
import time

from pglast import parser
from psycopg import pq
from psycopg.conninfo import conninfo_attempts, conninfo_to_dict, make_conninfo

import postgres
import sqlite


MAX_ROWS = 500
MAX_STATEMENT_BYTES = 1024 * 1024
MAX_RUN_BYTES = 8 * MAX_STATEMENT_BYTES

_SQLITE_IGNORED = re.compile(r"(?:\s++|;|--[^\n]*+|/\*[^*]*+(?:\*(?!/)[^*]*+)*+(?:\*/|$))*+")
_SQLITE_LEADING = re.compile(r"(?:\s++|--[^\n]*+|/\*[^*]*+(?:\*(?!/)[^*]*+)*+\*/)*+([a-zA-Z]+)")
_CELL_TRUNCATED = "[value too large to display]"


def _sqlite_spans(sql):
    start = 0
    for match in re.finditer(';', sql):
        end = match.end()
        text = sql[start:end]
        if sqlite3.complete_statement(text):
            if not _SQLITE_IGNORED.fullmatch(text):
                yield (start + len(text) - len(text.lstrip()), end)
            start = end
    tail = sql[start:]
    if not _SQLITE_IGNORED.fullmatch(tail):
        yield (start + len(tail) - len(tail.lstrip()), len(sql.rstrip()))


def _pg_gap_spans(sql, start, end):
    # libpg_query's fallback splitter can skip invalid statements without keywords.
    # Keep those fragments so the server returns their syntax errors in sequence.
    fragment = sql[start:end]
    first = None
    for token in parser.scan(fragment):
        text = fragment[token.start:token.end + 1]
        if text == ';':
            if first is not None:
                yield (first, start + token.end + 1)
                first = None
        elif not text.startswith(('--', '/*')) and first is None:
            first = start + token.start
    if first is not None:
        yield (first, start + len(fragment.rstrip()))


def _pg_spans(sql):
    try:
        slices = parser.split(sql, only_slices=True)
        fallback = False
    except parser.ParseError:
        fallback = True
        try:
            slices = parser.split(sql, with_parser=False, only_slices=True)
        except parser.ParseError as error:
            # An unterminated literal/comment can make even scanning fail. Preserve
            # completed statements before the bad token, then send the bad tail.
            index = error.args[1] if len(error.args) > 1 else None
            boundary = 0
            if index is not None:
                try:
                    for token in parser.scan(sql[:index]):
                        if sql[token.start:token.end + 1] == ';':
                            boundary = token.end + 1
                except parser.ParseError:
                    pass
            if boundary:
                yield from _pg_spans(sql[:boundary])
            yield (boundary, len(sql))
            return
    previous = 0
    for part in slices:
        start, end = part.start, part.stop
        if fallback and start > previous:
            yield from _pg_gap_spans(sql, previous, start)
        delimiter = end
        while delimiter < len(sql) and sql[delimiter].isspace():
            delimiter += 1
        if delimiter < len(sql) and sql[delimiter] == ';':
            end = delimiter + 1
        if start < end:
            yield (start, end)
        previous = end
    if fallback and previous < len(sql):
        yield from _pg_gap_spans(sql, previous, len(sql))


def _statements(sql, engine, mode, caret):
    if '\0' in sql:
        raise ValueError("SQL contains a NUL character")
    spans = _pg_spans(sql) if engine == 'postgresql' else _sqlite_spans(sql)
    if mode in ('script', 'selection'):
        yield from (sql[start:end] for start, end in spans)
    elif mode == 'caret':
        caret = max(0, min(len(sql), caret))
        previous = None
        for start, end in spans:
            if caret < end:
                if caret < start and previous is not None and sql[caret] == ';':
                    start, end = previous
                yield sql[start:end]
                return
            previous = (start, end)
        if previous is not None:
            start, end = previous
            yield sql[start:end]
    else:
        raise ValueError('Unknown run mode')


def _json_size(value):
    return len(json.dumps(value, ensure_ascii=True, separators=(',', ':')))


class Result:
    def __init__(self, statement=1, budget=MAX_STATEMENT_BYTES):
        self.statement = statement
        self.budget = min(MAX_STATEMENT_BYTES, budget)
        self.used = 0
        self.columns = []
        self.rows = []
        self.row_count = 0
        self.truncated = False
        self.has_columns = False

    def set_columns(self, columns):
        self.has_columns = True
        columns = list(columns)
        if any(len(name) > self.budget for name in columns):
            self.truncated = True
            return
        size = _json_size(columns)
        if size + 2 > self.budget:
            self.truncated = True
            return
        self.columns = columns
        self.used = size + 2  # The surrounding rows array.

    @property
    def wants_row(self):
        return bool(self.columns) and len(self.rows) < MAX_ROWS and self.used < self.budget

    def _display(self, value):
        if value is None:
            return None
        if isinstance(value, (bytes, memoryview, bytearray)):
            return f'[binary: {len(value)} bytes]'
        text = str(value)
        if len(text) > self.budget or _json_size(text) > self.budget:
            self.truncated = True
            return _CELL_TRUNCATED
        return text

    def add_row(self, values):
        self.row_count += 1
        if not self.wants_row:
            self.truncated = True
            return
        row = []
        size = 2 + bool(self.rows)
        for value in values:
            text = self._display(value)
            size += _json_size(text) + bool(row)
            if self.used + size > self.budget:
                self.truncated = True
                # Retain the first rows in order, never skip ahead to smaller rows.
                self.budget = self.used
                return
            row.append(text)
        self.rows.append(row)
        self.used += size

    def finish(self, command='', row_count=None, elapsed_ms=0, error=None):
        if row_count is None and self.has_columns:
            row_count = self.row_count
        result = {
            'statement': self.statement,
            'columns': self.columns,
            'rows': self.rows,
            'rowCount': row_count,
            'truncated': self.truncated,
            'elapsedMs': elapsed_ms,
            'command': command,
        }
        if error is not None:
            result['error'] = error
        return result


class Cancelled(Exception):
    pass


class Session:
    def __init__(self, profile, password):
        self.profile = profile
        self.password = password
        self._pg = profile['engine'] == 'postgresql'
        self._connection = None
        self._lock = threading.Lock()
        self._cancelled = threading.Event()
        self._interrupt = None
        self._running = False
        self._prepared = False
        self._closed = False
        self._disconnected = False
        self._state = 'idle'

    def state(self):
        with self._lock:
            if self._closed or self._disconnected:
                return 'disconnected'
            return 'running' if self._running or self._prepared else self._state

    def _state_from_driver(self):
        conn = self._connection
        if conn is None:
            return 'disconnected' if self._disconnected else 'idle'
        if self._pg:
            return {
                pq.TransactionStatus.IDLE: 'idle',
                pq.TransactionStatus.INTRANS: 'in transaction',
                pq.TransactionStatus.INERROR: 'failed transaction',
                pq.TransactionStatus.ACTIVE: 'running',
                pq.TransactionStatus.UNKNOWN: 'disconnected',
            }[conn.transaction_status]
        return 'in transaction' if conn.in_transaction else 'idle'

    @staticmethod
    def _poll_socket(connection, poll, deadline, cancelled=None):
        while True:
            if cancelled is not None and cancelled.is_set():
                raise Cancelled('Cancelled')
            status = poll()
            if status == pq.PollingStatus.OK:
                return
            if status == pq.PollingStatus.FAILED:
                raise RuntimeError(connection.error_message.decode('utf-8', 'replace').strip())
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError('PostgreSQL connection timed out')
            if status == pq.PollingStatus.READING:
                select.select([connection.socket], [], [], min(remaining, 0.1))
            elif status == pq.PollingStatus.WRITING:
                select.select([], [connection.socket], [], min(remaining, 0.1))

    def _connect_postgres(self):
        params = conninfo_to_dict(postgres.conninfo(self.profile, self.password))
        errors = []
        for attempt in conninfo_attempts(params):
            self._check_cancelled()
            conn = pq.PGconn.connect_start(make_conninfo(**attempt).encode('utf-8'))
            try:
                self._poll_socket(conn, conn.connect_poll, time.monotonic() + 5, self._cancelled)
                conn.nonblocking = 0
                conn.notice_handler = lambda notice: None
                return conn
            except Cancelled:
                conn.finish()
                raise
            except Exception as exc:
                conn.finish()
                errors.append(str(exc))
        raise RuntimeError('\n'.join(errors))

    def _connect(self):
        if self._connection is not None:
            return self._connection
        try:
            if self._pg:
                conn = self._connect_postgres()
            else:
                conn = sqlite.connect(self.profile)
            self._connection = conn
            return conn
        except Exception:
            with self._lock:
                self._disconnected = True
            raise

    def _drop_connection_locked(self):
        conn = self._connection
        self._connection = None
        self._disconnected = True
        if conn is not None:
            if self._pg:
                conn.finish()
            else:
                conn.close()

    def _interrupt_locked(self):
        if (self._running or self._prepared) and not self._cancelled.is_set():
            self._cancelled.set()
            if self._interrupt is not None:
                # Hold the lock through the cancellation request: the worker cannot
                # start another statement while cancellation is still in flight.
                try:
                    self._interrupt()
                except Exception as error:
                    # A failed cancellation handshake leaves its outcome unknown.
                    # Never reuse this connection for a later run.
                    self._disconnected = True
                    raise RuntimeError(self._error_text(error)) from None

    def cancel(self):
        with self._lock:
            self._interrupt_locked()

    def close(self):
        with self._lock:
            self._closed = True
            self._prepared = False
            if not self._running:
                self._drop_connection_locked()
            else:
                self._interrupt_locked()

    def _check_cancelled(self):
        if self._cancelled.is_set():
            raise Cancelled('Cancelled')

    def _error_text(self, error):
        message = str(error).strip() or type(error).__name__
        if self.password:
            message = message.replace(self.password, '[redacted]')
        sqlite_code = getattr(error, 'sqlite_errorname', None)
        if sqlite_code:
            message = f'{sqlite_code}: {message}'
        if len(message) > 16_384:
            message = message[:16_384] + ' [message truncated]'
        return message

    def _run_sqlite(self, conn, sql, result):
        with self._lock:
            self._check_cancelled()
            self._interrupt = conn.interrupt
        conn.set_progress_handler(lambda: int(self._cancelled.is_set()), 1000)
        cursor = conn.cursor()
        try:
            self._check_cancelled()
            cursor.execute(sql)
            if cursor.description is not None:
                result.set_columns(column[0] for column in cursor.description)
                for row in cursor:
                    result.add_row(row)
            word = _SQLITE_LEADING.match(sql)
            command = word.group(1).upper() if word else ''
            count = cursor.rowcount if cursor.rowcount >= 0 else None
            return command, count, None
        finally:
            cursor.close()
            conn.set_progress_handler(None, 0)
            with self._lock:
                self._interrupt = None

    @staticmethod
    def _pg_values(pgresult, row, bytea, result):
        for i, is_binary in enumerate(bytea):
            value = pgresult.get_value(row, i)
            if value is None:
                yield None
            elif is_binary:
                yield '[binary]'
            elif len(value) > result.budget:
                result.truncated = True
                yield _CELL_TRUNCATED
            else:
                yield value.decode('utf-8', 'replace')

    @staticmethod
    def _cancel_postgres(handle):
        handle.start()
        Session._poll_socket(handle, handle.poll, time.monotonic() + 5)

    @staticmethod
    def _pg_next_result(conn):
        # psycopg's binary PQgetResult wrapper holds the GIL. Wait for
        # socket readiness ourselves so the reader can process cancellation.
        while conn.is_busy():
            select.select([conn.socket], [], [])
            conn.consume_input()
        return conn.get_result()

    def _run_postgres(self, conn, sql, result):
        handle = None
        disconnect = False
        command, count, error = '', None, None
        bytea = None
        try:
            with self._lock:
                self._check_cancelled()
                handle = conn.cancel_conn()
                conn.send_query(sql.encode('utf-8'))
                conn.set_single_row_mode()
                self._interrupt = lambda: self._cancel_postgres(handle)
            while (pgresult := self._pg_next_result(conn)) is not None:
                try:
                    status = pgresult.status
                    if status in (pq.ExecStatus.SINGLE_TUPLE, pq.ExecStatus.TUPLES_OK):
                        if not result.has_columns:
                            result.set_columns((pgresult.fname(i) or b'').decode('utf-8', 'replace')
                                               for i in range(pgresult.nfields))
                            bytea = [pgresult.ftype(i) == 17 for i in range(pgresult.nfields)]
                        for row in range(pgresult.ntuples):
                            result.add_row(self._pg_values(pgresult, row, bytea, result))
                    if status in (pq.ExecStatus.COMMAND_OK, pq.ExecStatus.TUPLES_OK):
                        command = (pgresult.command_status or b'').decode('utf-8', 'replace')
                        count = pgresult.command_tuples
                    elif status in (pq.ExecStatus.COPY_IN, pq.ExecStatus.COPY_OUT, pq.ExecStatus.COPY_BOTH):
                        disconnect = True
                        error = 'Interactive COPY is unsupported. The session was disconnected to exit the COPY protocol.'
                        break
                    elif status not in (pq.ExecStatus.SINGLE_TUPLE, pq.ExecStatus.EMPTY_QUERY):
                        code = pgresult.error_field(pq.DiagnosticField.SQLSTATE)
                        message = pgresult.error_message.decode('utf-8', 'replace').strip()
                        error = f'{code.decode("ascii")}: {message}' if code else message or f'Unexpected PostgreSQL status {status}'
                finally:
                    pgresult.clear()
            if conn.status != pq.ConnStatus.OK:
                disconnect = True
                error = error or conn.error_message.decode('utf-8', 'replace').strip() or 'PostgreSQL connection lost'
            elif not disconnect and conn.parameter_status(b'client_encoding') != b'UTF8':
                disconnect = True
                error = error or 'Client encoding changed from UTF8; reconnect to continue.'
        except Cancelled:
            raise
        except Exception:
            disconnect = True
            raise
        finally:
            with self._lock:
                self._interrupt = None
                if handle is not None:
                    handle.finish()
                if disconnect:
                    self._drop_connection_locked()
        return command, count, error

    def prepare(self):
        with self._lock:
            if self._running or self._prepared:
                raise RuntimeError('A statement is already running in this console')
            if self._closed or self._disconnected:
                raise RuntimeError('Session disconnected; reconnect before running SQL')
            self._prepared = True
            self._cancelled.clear()

    def run(self, sql, mode, caret, emit):
        with self._lock:
            if self._running:
                raise RuntimeError('A statement is already running in this console')
            if self._closed or self._disconnected:
                raise RuntimeError('Session disconnected; reconnect before running SQL')
            self._running = True
            if not self._prepared:
                self._cancelled.clear()
            self._prepared = False
            cancelled_before_run = self._cancelled.is_set()
        remaining = MAX_RUN_BYTES
        statement = 0
        try:
            if cancelled_before_run:
                emit(Result().finish(error='Cancelled'))
            statements = iter(_statements(sql, self.profile['engine'], mode, caret))
            while not self._cancelled.is_set():
                statement += 1
                started = time.monotonic()
                result = Result(statement, remaining)
                command, count, error = '', None, None
                try:
                    text = next(statements, None)
                    if text is None:
                        break
                    self._check_cancelled()
                    conn = self._connect()
                    self._check_cancelled()
                    execute = self._run_postgres if self._pg else self._run_sqlite
                    command, count, error = execute(conn, text, result)
                    if error:
                        error = self._error_text(error)
                except Exception as exc:
                    error = self._error_text(exc)
                remaining = max(0, remaining - result.used)
                emit(result.finish(command, count, round((time.monotonic() - started) * 1000, 2), error))
                if error or self._disconnected:
                    break
        finally:
            with self._lock:
                try:
                    if self._closed or self._disconnected:
                        self._drop_connection_locked()
                    self._state = self._state_from_driver()
                    if self._state == 'disconnected':
                        self._drop_connection_locked()
                finally:
                    self._running = False
        return {'state': self.state()}
