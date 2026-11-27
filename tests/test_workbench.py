import json
import os
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SERVER = ROOT / 'mods/sql/helper/server.py'


class Client:
    def __init__(self, directory):
        info = json.loads(subprocess.check_output([sys.executable, str(SERVER), 'bootstrap', directory]))
        self.socket = socket.create_connection(('127.0.0.1', info['port']), timeout=10)
        self.reader = self.socket.makefile('rb')
        self.next = 0
        self.send({'token': info['token']})
        assert self.read() == {'ok': True}

    def send(self, data):
        self.socket.sendall((json.dumps(data) + '\n').encode())

    def read(self):
        return json.loads(self.reader.readline())

    def request(self, op, **args):
        self.next += 1
        self.send(dict(id=self.next, op=op, args=args))
        return self.next

    def collect(self, id):
        results = []
        while True:
            msg = self.read()
            assert msg['id'] == id, msg
            if msg.get('event') == 'result':
                results.append(msg['value'])
            elif msg['ok']:
                return msg['value'], results
            else:
                raise RuntimeError(msg['error'])

    def call(self, op, **args):
        return self.collect(self.request(op, **args))[0]

    def close(self):
        self.reader.close()
        self.socket.close()


class Contract:
    engine = 'sqlite'

    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.client = Client(self.directory.name)
        self.addCleanup(lambda: self.client.close())
        self.path = str(Path(self.directory.name) / 'db.sqlite3')
        sqlite3.connect(self.path).close()
        profile = dict(name='Test', engine=self.engine, dialect='ansi')
        password = None
        if self.engine == 'sqlite':
            profile['path'] = self.path
            self.schema = 'main'
        else:
            profile.update(host='127.0.0.1', port=int(os.environ['HERDR_SQL_TEST_PGPORT']), database='postgres', user='postgres', sslmode='disable')
            password = 'sql-test'
            self.schema = 'public'
        self.source = self.client.call('save', profile=profile, password=password)['id']
        self.addCleanup(self.remove_source)
        self.run_sql('DROP VIEW IF EXISTS author_view; DROP TABLE IF EXISTS books; DROP TABLE IF EXISTS authors; DROP TABLE IF EXISTS "odd.""name"; CREATE TABLE authors(id INTEGER PRIMARY KEY, name TEXT); CREATE TABLE books(id INTEGER PRIMARY KEY, author_id INTEGER REFERENCES authors(id)); CREATE INDEX books_author ON books(author_id); CREATE VIEW author_view AS SELECT name FROM authors; CREATE TABLE "odd.""name"(id INTEGER);')

    def remove_source(self):
        if any(p['id'] == self.source for p in self.client.call('profiles')):
            self.client.call('remove', source=self.source)

    def run_sql(self, sql, console='a', mode='script', caret=0):
        _, events = self.client.collect(self.client.request('run', source=self.source, console=console, sql=sql, mode=mode, caret=caret))
        return events

    def test_catalog(self):
        c = self.client
        self.assertIn(self.schema, c.call('schemas', source=self.source))
        objects = c.call('objects', source=self.source, schema=self.schema)
        self.assertIn('odd."name', [o['name'] for o in objects])
        book = c.call('describe', source=self.source, schema=self.schema, name='books')
        self.assertEqual([col['name'] for col in book['columns']], ['id', 'author_id'])
        self.assertTrue(any(k['kind'] == 'foreign' and k['columns'] == ['author_id'] for k in book['keys']))
        self.assertTrue(any(i['columns'] == ['author_id'] for i in book['indexes']))
        preview = c.call('preview', source=self.source, schema=self.schema, name='odd."name')
        self.assertEqual(preview['columns'], ['id'])
        self.assertEqual(preview['rows'], [])
        self.assertTrue(any(o['name'] == 'author_view' and o['kind'] == 'view' for o in objects))
        self.run_sql('ALTER TABLE authors ADD COLUMN email TEXT', console='b')
        columns = c.call('describe', source=self.source, schema=self.schema, name='authors')['columns']
        self.assertIn('email', [column['name'] for column in columns])

    def test_results_and_selection(self):
        events = self.run_sql("SELECT '🍋;x' AS fruit", mode='selection')
        self.assertEqual(events[0]['rows'], [['🍋;x']])
        sql = "SELECT '🍋'; SELECT 42; INSERT INTO authors VALUES (1,'no');"
        events = self.run_sql(sql, mode='caret', caret=sql.index('42'))
        self.assertEqual(events[0]['rows'], [['42']])
        self.assertEqual(self.run_sql('SELECT count(*) FROM authors')[0]['rows'], [['0']])
        self.assertEqual(self.run_sql('  ', mode='selection'), [])
        result = self.run_sql("SELECT NULL AS a, '' AS a, 9007199254740993 AS n")[0]
        self.assertEqual(result['columns'], ['a', 'a', 'n'])
        self.assertEqual(result['rows'], [[None, '', '9007199254740993']])
        self.assertEqual(self.run_sql('SELECT name FROM authors')[0]['columns'], ['name'])
        large = self.run_sql('WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<501) SELECT i FROM n')[0]
        self.assertEqual(len(large['rows']), 500)
        self.assertTrue(large['truncated'])

    def test_sessions(self):
        self.run_sql('CREATE TEMP TABLE temp_test(i INTEGER); INSERT INTO temp_test VALUES (7)')
        self.assertEqual(self.run_sql('SELECT i FROM temp_test')[0]['rows'], [['7']])
        self.assertTrue(self.run_sql('SELECT i FROM temp_test', console='b')[0]['error'])
        self.run_sql("BEGIN; INSERT INTO authors VALUES (1,'test'); ROLLBACK;")
        self.assertEqual(self.run_sql('SELECT count(*) FROM authors', console='b')[0]['rows'], [['0']])
        events = self.run_sql("INSERT INTO authors VALUES (2,'yes'); SELECT * FROM nonexistent; INSERT INTO authors VALUES (3,'no');")
        self.assertEqual(len(events), 2)
        self.assertTrue(events[-1]['error'])
        self.assertEqual(self.run_sql('SELECT id FROM authors')[0]['rows'], [['2']])

    def test_cancel(self):
        sql = 'SELECT pg_sleep(30)' if self.engine == 'postgresql' else 'WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1000000000) SELECT sum(i) FROM n'
        run = self.client.request('run', source=self.source, console='a', sql='SELECT 1; '+sql+'; SELECT 3', mode='script', caret=0)
        self.assertEqual(self.client.read()['value']['rows'], [['1']])
        other = self.client.request('run', source=self.source, console='b', sql='SELECT 2', mode='script', caret=0)
        cancel = self.client.request('cancel', console='a', run=run)
        waiting = {run, other, cancel}
        events = {run: [], other: []}
        while waiting:
            msg = self.client.read()
            if msg.get('event') == 'result':
                events[msg['id']].append(msg['value'])
            else:
                self.assertTrue(msg['ok'], msg)
                waiting.remove(msg['id'])
        self.assertEqual(events[other][0]['rows'], [['2']])
        self.assertFalse(any(e['statement'] == 3 for e in events[run]))
        self.assertEqual(self.run_sql('SELECT 4')[0]['rows'], [['4']])

    def test_disconnect_rolls_back(self):
        self.run_sql("BEGIN; INSERT INTO authors VALUES (1,'pending')")
        profiles = self.client.call('profiles')
        self.client.close()
        self.client = Client(self.directory.name)
        self.assertEqual(self.client.call('profiles'), profiles)
        self.assertIn(self.schema, self.client.call('schemas', source=self.source))
        self.assertEqual(self.run_sql('SELECT count(*) FROM authors')[0]['rows'], [['0']])

    def test_draft_and_restart(self):
        draft = self.client.call('saveDraft', source=self.source, name='Draft', text='SELECT 1')
        self.client.close()
        self.client = Client(self.directory.name)
        self.assertEqual(self.client.call('profiles')[0]['id'], self.source)
        self.assertEqual(self.client.call('drafts', source=self.source), [draft])
        self.client.call('remove', source=self.source)
        self.assertEqual(self.client.call('profiles'), [])
        if self.engine == 'sqlite':
            with sqlite3.connect(self.path) as db:
                self.assertEqual(db.execute('SELECT count(*) FROM authors').fetchone(), (0,))


class SQLiteTest(Contract, unittest.TestCase):
    def test_invalid_path(self):
        missing = self.path + '.missing'
        with self.assertRaises(RuntimeError):
            self.client.call('test', profile=dict(name='Typo', engine='sqlite', path=missing))
        self.assertFalse(Path(missing).exists())

    def test_trigger(self):
        events = self.run_sql("CREATE TRIGGER author_added AFTER INSERT ON authors BEGIN INSERT INTO books VALUES (new.id,new.id); UPDATE authors SET name='trigger;done' WHERE id=new.id; END; INSERT INTO authors VALUES (8,'start'); SELECT name FROM authors;")
        self.assertEqual(len(events), 3)
        self.assertEqual(events[-1]['rows'], [['trigger;done']])


if os.getenv('HERDR_SQL_TEST_PGPORT'):
    class PostgreSQLTest(Contract, unittest.TestCase):
        engine = 'postgresql'

        def test_password_survives_test_edit_and_new_helper(self):
            profile = self.client.call('profiles')[0]
            self.client.call('test', profile=profile, password='')
            profile['name'] = 'Renamed'
            self.client.call('save', profile=profile, password='')
            with self.assertRaises(RuntimeError):
                self.client.call('test', profile=profile, password='not-the-password')
            self.client.close()
            self.client = Client(self.directory.name)
            self.assertIn('public', self.client.call('schemas', source=self.source))
            self.assertEqual(self.run_sql('SELECT 1')[0]['rows'], [['1']])
            self.client.call('credentials', source=self.source, password='')
            with self.assertRaisesRegex(RuntimeError, 'PostgreSQL is reachable, but requires a password'):
                self.client.call('test', profile=profile, password='')
            self.client.call('disconnect', console='a')
            self.client.call('credentials', source=self.source, password='sql-test')
            self.assertEqual(self.run_sql('SELECT 2')[0]['rows'], [['2']])

        def test_console_falls_back_to_reachable_address(self):
            profile = self.client.call('profiles')[0]
            profile['host'] = 'localhost'
            self.client.call('save', profile=profile, password='sql-test')
            self.client.call('test', profile=profile, password='')
            self.assertEqual(self.run_sql('SELECT 1', console='localhost')[0]['rows'], [['1']])

        def test_unresponsive_connection(self):
            profile = self.client.call('profiles')[0]
            with socket.socket() as stalled:
                stalled.bind(('127.0.0.1', 0))
                stalled.listen()
                profile['port'] = stalled.getsockname()[1]
                with self.assertRaisesRegex(RuntimeError, 'timeout|timed out'):
                    self.client.call('test', profile=profile, password='sql-test')
            self.assertEqual(self.run_sql('SELECT 1')[0]['rows'], [['1']])

        def test_function_and_bad_password(self):
            events = self.run_sql("CREATE OR REPLACE FUNCTION sql_workbench_test() RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN 'inside;body'; END $$; SELECT sql_workbench_test(); DROP FUNCTION sql_workbench_test();")
            self.assertEqual(len(events), 3)
            self.assertEqual(events[1]['rows'], [['inside;body']])
            profile = self.client.call('profiles')[0]
            secret = 'wrong-password-disposable-test'
            with self.assertRaises(RuntimeError) as failure:
                self.client.call('test', profile=profile, password=secret)
            self.assertNotIn(secret, str(failure.exception))
            self.assertNotIn(secret.encode(), (Path(self.directory.name) / 'profiles.sqlite3').read_bytes())


if __name__ == '__main__':
    unittest.main()
