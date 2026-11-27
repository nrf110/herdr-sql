import json
import sqlite3
import uuid
from contextlib import contextmanager
from pathlib import Path


class Profiles:
    def __init__(self, directory):
        self.path = Path(directory) / 'profiles.sqlite3'
        self.path.touch(mode=0o600, exist_ok=True)
        self.path.chmod(0o600)
        with self.db() as db:
            db.execute('CREATE TABLE IF NOT EXISTS profiles (id TEXT PRIMARY KEY, data TEXT NOT NULL)')
            db.execute('CREATE TABLE IF NOT EXISTS drafts (id TEXT PRIMARY KEY, source TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE, name TEXT NOT NULL, text TEXT NOT NULL)')

    @contextmanager
    def db(self):
        db = sqlite3.connect(self.path)
        try:
            db.execute('PRAGMA foreign_keys=ON')
            with db:
                yield db
        finally:
            db.close()

    @staticmethod
    def validate(profile):
        engine = profile.get('engine')
        name = str(profile.get('name', '')).strip()
        dialect = profile.get('dialect', engine)
        if not name or engine not in ('sqlite', 'postgresql') or dialect not in ('ansi', engine):
            raise ValueError('Enter a name, engine and valid dialect')
        clean = dict(name=name, engine=engine, dialect=dialect)
        if engine == 'sqlite':
            path = profile.get('path', '')
            if not Path(path).is_absolute():
                raise ValueError('Enter an absolute desktop database path')
            clean['path'] = path
        else:
            for key in ('host', 'database', 'user'):
                value = str(profile.get(key, '')).strip()
                if not value:
                    raise ValueError(f'Enter PostgreSQL {key}')
                clean[key] = value
            clean['port'] = int(profile.get('port') or 5432)
            if not 1 <= clean['port'] <= 65535:
                raise ValueError('Invalid PostgreSQL port')
            clean['sslmode'] = profile.get('sslmode') or 'verify-full'
            if clean['sslmode'] not in ('verify-full', 'verify-ca', 'require', 'disable'):
                raise ValueError('Invalid SSL mode')
            if profile.get('sslrootcert'):
                clean['sslrootcert'] = profile['sslrootcert']
        return clean

    def list(self):
        with self.db() as db:
            return [dict(json.loads(data), id=id) for id, data in db.execute('SELECT id,data FROM profiles ORDER BY rowid')]

    def get(self, source):
        with self.db() as db:
            row = db.execute('SELECT data FROM profiles WHERE id=?', (source,)).fetchone()
        if row is None:
            raise ValueError('Data source no longer exists')
        return dict(json.loads(row[0]), id=source)

    def save(self, profile):
        clean = self.validate(profile)
        id = profile.get('id') or str(uuid.uuid4())
        with self.db() as db:
            if profile.get('id'):
                if not db.execute('UPDATE profiles SET data=? WHERE id=?', (json.dumps(clean), id)).rowcount:
                    raise ValueError('Data source no longer exists')
            else:
                db.execute('INSERT INTO profiles VALUES (?,?)', (id, json.dumps(clean)))
        return dict(clean, id=id)

    def remove(self, source):
        with self.db() as db:
            db.execute('DELETE FROM profiles WHERE id=?', (source,))

    def drafts(self, source):
        with self.db() as db:
            return [dict(id=id, name=name, text=text) for id, name, text in db.execute('SELECT id,name,text FROM drafts WHERE source=? ORDER BY name', (source,))]

    def save_draft(self, source, name, text, id=None):
        if not name.strip():
            raise ValueError('Enter a draft name')
        with self.db() as db:
            if id:
                if not db.execute('UPDATE drafts SET name=?,text=? WHERE id=? AND source=?', (name, text, id, source)).rowcount:
                    raise ValueError('Draft no longer exists')
            else:
                id = str(uuid.uuid4())
                db.execute('INSERT INTO drafts VALUES (?,?,?,?)', (id, source, name, text))
        return dict(id=id, name=name, text=text)
