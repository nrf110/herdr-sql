import re
import sqlite3
from contextlib import closing
from pathlib import Path
from time import perf_counter


def connect(profile, readonly=False):
    path = Path(profile['path']).expanduser()
    if not path.is_absolute():
        raise ValueError('SQLite database path must be absolute')
    uri = path.as_uri() + ('?mode=ro' if readonly else '?mode=rw')
    connection = sqlite3.connect(uri, uri=True, isolation_level=None, check_same_thread=False)
    connection.row_factory = sqlite3.Row
    return connection


def _schema(schema):
    if schema != 'main':
        raise ValueError('Only the main database is available in the SQLite catalog')


def _identifier(name):
    return '"' + name.replace('"', '""') + '"'


_RELATIONS = """
    SELECT name, type AS kind FROM main.sqlite_schema
    WHERE type IN ('table', 'view') AND lower(substr(name, 1, 7)) <> 'sqlite_'
"""


def _relation(connection, name):
    relation = connection.execute(_RELATIONS + ' AND name = ?', (name,)).fetchone()
    if relation is None:
        raise ValueError('Object not found in the SQLite catalog')
    return relation


def schemas(profile, password):
    with closing(connect(profile, readonly=True)) as connection:
        connection.execute('SELECT 1 FROM main.sqlite_schema LIMIT 1').fetchone()
        return ['main']


def objects(profile, password, schema):
    _schema(schema)
    with closing(connect(profile, readonly=True)) as connection:
        return [dict(row, schema=schema) for row in connection.execute(_RELATIONS + ' ORDER BY name')]


def _columns(connection, name):
    return connection.execute("SELECT * FROM pragma_table_xinfo(?, 'main') ORDER BY cid", (name,)).fetchall()


def _primary_columns(columns):
    return sorted((column for column in columns if column['pk']), key=lambda column: column['pk'])


_INDEX_TOKENS = re.compile(r"""--[^\r\n]*|/\*.*?\*/|'(?:''|[^'])*'|"(?:""|[^"])*"|`(?:``|[^`])*`|\[[^\]]*\]|[(),]""", re.DOTALL)


def _index_terms(definition):
    terms = []
    depth = 0
    start = 0
    for match in _INDEX_TOKENS.finditer(definition):
        token = match.group()
        if token == '(':
            if depth == 0:
                start = match.end()
            depth += 1
        elif token == ',' and depth == 1:
            terms.append(definition[start:match.start()].strip())
            start = match.end()
        elif token == ')' and depth:
            depth -= 1
            if depth == 0:
                terms.append(definition[start:match.start()].strip())
                break
    return terms


def _index(connection, index):
    name = index['name']
    stored = connection.execute(
        "SELECT sql FROM main.sqlite_schema WHERE type = 'index' AND name = ?", (name,)
    ).fetchone()
    definition = stored['sql'] if stored is not None else None
    terms = _index_terms(definition) if definition else []
    columns = []
    for column in connection.execute("SELECT * FROM pragma_index_xinfo(?, 'main') ORDER BY seqno", (name,)):
        if not column['key']:
            continue
        if column['cid'] == -2:
            columns.append(terms[column['seqno']])
        elif column['cid'] == -1:
            columns.append('rowid')
        else:
            columns.append(column['name'])
    return {'name': name, 'unique': bool(index['unique']), 'columns': columns, 'definition': definition}


def describe(profile, password, schema, name):
    _schema(schema)
    with closing(connect(profile, readonly=True)) as connection:
        connection.execute('BEGIN')
        _relation(connection, name)
        raw_columns = _columns(connection, name)
        primary = _primary_columns(raw_columns)
        raw_indexes = connection.execute("SELECT * FROM pragma_index_list(?, 'main') ORDER BY name", (name,)).fetchall()
        primary_index = next((index['name'] for index in raw_indexes if index['origin'] == 'pk'), None)
        rowid_column = None
        if len(primary) == 1 and primary[0]['type'].upper() == 'INTEGER' and primary_index is None:
            rowid_column = primary[0]['name']
        columns = [
            {'name': column['name'], 'type': column['type'], 'nullable': not column['notnull'] and column['name'] != rowid_column,
             'default': column['dflt_value']}
            for column in raw_columns
        ]
        keys = []
        if primary:
            keys.append({'name': primary_index or 'PRIMARY KEY', 'kind': 'primary',
                         'columns': [column['name'] for column in primary]})
        foreign = {}
        for row in connection.execute("SELECT * FROM pragma_foreign_key_list(?, 'main') ORDER BY id, seq", (name,)):
            foreign.setdefault(row['id'], []).append(row)
        for key_id, rows in foreign.items():
            target_table = rows[0]['table']
            target_primary = _primary_columns(_columns(connection, target_table)) if any(row['to'] is None for row in rows) else []
            keys.append({
                'name': f'FOREIGN KEY {key_id + 1}', 'kind': 'foreign', 'columns': [row['from'] for row in rows],
                'targetSchema': schema, 'targetTable': target_table,
                'targetColumns': [row['to'] if row['to'] is not None else target_primary[i]['name'] if i < len(target_primary) else None
                                  for i, row in enumerate(rows)],
            })
        return {'columns': columns, 'keys': keys, 'indexes': [_index(connection, index) for index in raw_indexes]}


def preview(profile, password, schema, name):
    from execution import Result

    _schema(schema)
    start = perf_counter()
    with closing(connect(profile, readonly=True)) as connection:
        connection.execute('BEGIN')
        _relation(connection, name)
        cursor = connection.execute(f'SELECT * FROM {_identifier(schema)}.{_identifier(name)} LIMIT 100')
        result = Result(statement=1, budget=1048576)
        result.set_columns([column[0] for column in cursor.description])
        for row in cursor:
            result.add_row(row)
    return result.finish(command='SELECT', elapsed_ms=round((perf_counter() - start) * 1000))
