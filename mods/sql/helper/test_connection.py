import json
import sys

import postgres
import sqlite
from credentials import Credentials, identity
from profiles import Profiles


def main():
    directory = sys.argv[1]
    args = json.load(sys.stdin)
    password = args.get('password')
    try:
        store = Profiles(directory)
        profile = store.validate(args['profile'])
        if not password and args['profile'].get('id') and profile['engine'] == 'postgresql':
            before = store.get(args['profile']['id'])
            if identity(before) == identity(profile):
                password = Credentials(directory).get(before['id'])
        db = sqlite.connect(profile) if profile['engine'] == 'sqlite' else postgres.connect(profile, password)
        try:
            if profile['engine'] == 'sqlite':
                db.execute('SELECT 1 FROM main.sqlite_schema LIMIT 1').fetchall()
        finally:
            db.close()
        print(json.dumps({'ok': True}))
    except Exception as exc:
        message = str(exc) or type(exc).__name__
        if password:
            message = message.replace(password, '[redacted]')
        elif 'no password supplied' in message:
            message = 'PostgreSQL is reachable, but requires a password. Enter it in the Password field and save the data source, or configure a libpq password file.'
        print(json.dumps({'ok': False, 'error': message}))


if __name__ == '__main__':
    main()
