from time import perf_counter

import psycopg
from psycopg import sql
from psycopg.conninfo import make_conninfo
from psycopg.rows import dict_row


def conninfo(profile, password):
    params = {
        'host': profile['host'],
        'port': profile.get('port') or 5432,
        'dbname': profile['database'],
        'user': profile['user'],
        'sslmode': profile.get('sslmode') or 'verify-full',
        'client_encoding': 'UTF8',
        'connect_timeout': 5,
    }
    if profile.get('sslrootcert'):
        params['sslrootcert'] = profile['sslrootcert']
    if password:
        params['password'] = password
    return make_conninfo(**params)


def connect(profile, password, readonly=False):
    connection = psycopg.connect(conninfo(profile, password))
    if readonly:
        connection.read_only = True
        connection.isolation_level = psycopg.IsolationLevel.REPEATABLE_READ
    return connection


_SCHEMA_FILTER = """
    n.nspname <> 'information_schema' AND left(n.nspname, 3) <> 'pg_'
    AND has_schema_privilege(n.oid, 'USAGE')
"""
_RELATION_FILTER = """
    c.relkind IN ('r', 'p', 'v', 'm')
    AND (has_table_privilege(c.oid, 'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
         OR has_any_column_privilege(c.oid, 'SELECT,INSERT,UPDATE,REFERENCES'))
"""
_RELATIONS = f"""
    FROM pg_catalog.pg_class c
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE {_SCHEMA_FILTER} AND {_RELATION_FILTER}
"""


def _relation(cursor, schema, name):
    cursor.execute('SELECT c.oid ' + _RELATIONS + ' AND n.nspname = %s AND c.relname = %s', (schema, name))
    row = cursor.fetchone()
    if row is None:
        raise ValueError('Object not found or not accessible in the PostgreSQL catalog')
    return row['oid']


def schemas(profile, password):
    with connect(profile, password, readonly=True) as connection:
        return [name for (name,) in connection.execute(f"""
            SELECT n.nspname FROM pg_catalog.pg_namespace n
            WHERE {_SCHEMA_FILTER}
            ORDER BY array_position(current_schemas(false), n.nspname) NULLS LAST, n.nspname
        """)]


def objects(profile, password, schema):
    with connect(profile, password, readonly=True) as connection, connection.cursor(row_factory=dict_row) as cursor:
        cursor.execute("""
            SELECT n.nspname AS schema, c.relname AS name,
                   CASE c.relkind WHEN 'r' THEN 'table' WHEN 'p' THEN 'partitioned table'
                        WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' END AS kind
        """ + _RELATIONS + ' AND n.nspname = %s ORDER BY c.relname', (schema,))
        return cursor.fetchall()


def describe(profile, password, schema, name):
    with connect(profile, password, readonly=True) as connection, connection.cursor(row_factory=dict_row) as cursor:
        oid = _relation(cursor, schema, name)
        cursor.execute("""
            SELECT a.attname AS name, format_type(a.atttypid, a.atttypmod) AS type,
                   NOT (a.attnotnull OR (t.typtype = 'd' AND t.typnotnull)) AS nullable,
                   pg_get_expr(d.adbin, d.adrelid) AS "default"
            FROM pg_catalog.pg_attribute a
            JOIN pg_catalog.pg_type t ON t.oid = a.atttypid
            LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
            WHERE a.attrelid = %s AND a.attnum > 0 AND NOT a.attisdropped
            ORDER BY a.attnum
        """, (oid,))
        columns = cursor.fetchall()
        cursor.execute("""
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
            WHERE c.conrelid = %s AND c.contype IN ('p', 'f')
            ORDER BY c.contype DESC, c.conname
        """, (oid,))
        keys = cursor.fetchall()
        for key in keys:
            if key['kind'] == 'primary':
                del key['targetSchema'], key['targetTable'], key['targetColumns']
        cursor.execute("""
            SELECT r.relname AS name, i.indisunique AS "unique",
                   ARRAY(SELECT COALESCE(a.attname::text, pg_get_indexdef(i.indexrelid, k.pos::int, true))
                         FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, pos)
                         LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                         ORDER BY k.pos) AS columns,
                   pg_get_indexdef(i.indexrelid) AS definition
            FROM pg_catalog.pg_index i
            JOIN pg_catalog.pg_class r ON r.oid = i.indexrelid
            WHERE i.indrelid = %s
            ORDER BY r.relname
        """, (oid,))
        return {'columns': columns, 'keys': keys, 'indexes': cursor.fetchall()}


def preview(profile, password, schema, name):
    from execution import Result

    start = perf_counter()
    with connect(profile, password, readonly=True) as connection:
        with connection.cursor(row_factory=dict_row) as cursor:
            _relation(cursor, schema, name)
        with connection.cursor(name='sql_preview') as cursor:
            cursor.itersize = 1
            cursor.execute(sql.SQL('SELECT * FROM {} LIMIT 100').format(sql.Identifier(schema, name)))
            result = Result(statement=1, budget=1048576)
            result.set_columns([column.name for column in cursor.description])
            for row in cursor:
                result.add_row(row)
    return result.finish(command='SELECT', elapsed_ms=round((perf_counter() - start) * 1000))
