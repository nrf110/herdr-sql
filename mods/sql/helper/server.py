import concurrent.futures
import hmac
import json
import os
import secrets
import socket
import subprocess
import sys
import threading
import time
from credentials import Credentials, identity
from pathlib import Path

from profiles import Profiles

MAX_FRAME = 4 * 1024 * 1024


def frame(value):
    data = json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode('utf-8') + b'\n'
    if len(data) > MAX_FRAME:
        raise ValueError('Response exceeds 4 MiB')
    return data


def read_frame(reader):
    line = reader.readline(MAX_FRAME + 1)
    if not line:
        return None
    if len(line) > MAX_FRAME or not line.endswith(b'\n'):
        raise ValueError('Invalid or oversized frame (4 MiB limit)')
    return json.loads(line)


class Owner:
    def __init__(self, conn, directory):
        self.conn = conn
        self.store = Profiles(directory)
        self.credentials = Credentials(directory)
        self.passwords = {}
        self.sessions = {}
        self.active = {}
        self.lock = threading.RLock()
        self.write_lock = threading.Lock()
        self.pool = concurrent.futures.ThreadPoolExecutor(max_workers=8)
        self.closed = False

    def send(self, value):
        data = frame(value)
        with self.write_lock:
            if not self.closed:
                self.conn.sendall(data)

    def reply(self, id, value=None, error=None):
        self.send(dict(id=id, ok=False, error=error) if error else dict(id=id, ok=True, value=value))

    def error(self, exc):
        text = str(exc) or type(exc).__name__
        with self.lock:
            for secret in self.passwords.values():
                if secret:
                    text = text.replace(secret, '[redacted]')
        return text

    def password(self, profile):
        if profile['engine'] != 'postgresql':
            return None
        password = self.credentials.get(profile['id'])
        with self.lock:
            self.passwords[profile['id']] = password
        return password

    def dispatch(self, request):
        id, op, args = request['id'], request['op'], request.get('args', {})
        if op == 'cancel':
            with self.lock:
                if self.active.get(args['console']) == args['run']:
                    session = self.sessions.get(args['console'])
                    if session:
                        session[1].cancel()
            self.reply(id, None)
            return
        if op == 'run':
            self.start_run(id, args)
            return
        if op == 'disconnect':
            self.disconnect(args['console'])
            self.reply(id, None)
            return
        self.pool.submit(self.other, id, op, args)

    def start_run(self, id, args):
        from execution import Session
        console, source = args['console'], args['source']
        with self.lock:
            if console in self.active:
                raise ValueError('Console is already running')
            profile = self.store.get(source)
            if console not in self.sessions:
                executor = concurrent.futures.ThreadPoolExecutor(max_workers=1)
                self.sessions[console] = (source, Session(profile, self.password(profile)), executor)
            bound, session, executor = self.sessions[console]
            if source != bound:
                raise ValueError('Console is bound to another source')
            session.prepare()
            self.active[console] = id
            executor.submit(self.run, id, console, session, args)

    def run(self, id, console, session, args):
        try:
            def emit(result):
                self.send(dict(id=id, event='result', value=result))
            value = session.run(args['sql'], args['mode'], args.get('caret', 0), emit)
            with self.lock:
                self.active.pop(console, None)
            self.reply(id, value)
        except Exception as exc:
            with self.lock:
                self.active.pop(console, None)
            self.reply(id, error=self.error(exc))

    def disconnect(self, console):
        with self.lock:
            entry = self.sessions.pop(console, None)
            if entry:
                _, session, executor = entry
                session.close()
                executor.shutdown(wait=False)

    def other(self, id, op, args):
        try:
            self.reply(id, self.operation(op, args))
        except Exception as exc:
            text = self.error(exc)
            password = args.get('password')
            if password:
                text = text.replace(password, '[redacted]')
            self.reply(id, error=text)

    def operation(self, op, args):
        import postgres
        import sqlite
        if op == 'profiles':
            return self.store.list()
        if op == 'save':
            proposed = args['profile']
            before = self.store.get(proposed['id']) if proposed.get('id') else None
            profile = self.store.save(proposed)
            try:
                if profile['engine'] == 'postgresql' and args.get('password'):
                    self.credentials.set(profile['id'], args['password'])
                elif before and before['engine'] == 'postgresql' and identity(before) != identity(profile):
                    self.credentials.set(profile['id'], None)
            except Exception:
                if before:
                    self.store.save(before)
                else:
                    self.store.remove(profile['id'])
                raise
            return profile
        if op == 'test':
            try:
                check = subprocess.run(
                    [sys.executable, str(Path(__file__).with_name('test_connection.py')), str(self.store.path.parent)],
                    input=json.dumps(args), text=True, stdout=subprocess.PIPE,
                    stderr=subprocess.DEVNULL, timeout=15, check=True,
                )
            except subprocess.TimeoutExpired:
                raise RuntimeError('Connection test timed out. Check the host, port, SSL settings and any Keychain prompt.') from None
            except subprocess.CalledProcessError:
                raise RuntimeError('Connection test process stopped unexpectedly.') from None
            result = json.loads(check.stdout)
            if not result['ok']:
                raise RuntimeError(result['error'])
            return None
        source = args['source']
        if op == 'remove':
            profile = self.store.get(source)
            if profile['engine'] == 'postgresql':
                self.credentials.set(source, None)
            self.store.remove(source)
            with self.lock:
                self.passwords.pop(source, None)
                for console, (bound, _, _) in list(self.sessions.items()):
                    if bound == source:
                        self.disconnect(console)
            return None
        profile = self.store.get(source)
        if op == 'credentials':
            if profile['engine'] != 'postgresql':
                raise ValueError('Passwords are only used by PostgreSQL sources')
            self.credentials.set(source, args.get('password'))
            with self.lock:
                self.passwords[source] = args.get('password') or None
            return None
        if op == 'drafts':
            return self.store.drafts(source)
        if op == 'saveDraft':
            return self.store.save_draft(source, args['name'], args['text'], args.get('id'))
        if op in ('schemas', 'objects', 'describe', 'preview'):
            module = sqlite if profile['engine'] == 'sqlite' else postgres
            names = [args[k] for k in ('schema', 'name') if k in args]
            return getattr(module, op)(profile, self.password(profile), *names)
        raise ValueError('Unknown operation')

    def close(self):
        self.closed = True
        with self.lock:
            for console in list(self.sessions):
                self.disconnect(console)
        self.pool.shutdown(wait=False, cancel_futures=True)
        self.conn.close()


def serve(directory, ready):
    os.umask(0o077)
    token = secrets.token_hex(32)
    listener = socket.socket()
    listener.bind(('127.0.0.1', 0))
    listener.listen(16)
    listener.settimeout(0.2)
    with os.fdopen(ready, 'wb') as pipe:
        pipe.write(frame(dict(port=listener.getsockname()[1], token=token)))
    chosen = threading.Event()
    guard = threading.Lock()
    owner = []

    def handshake(conn):
        keep = False
        reader = None
        try:
            conn.settimeout(1)
            reader = conn.makefile('rb')
            auth = read_frame(reader)
            if not isinstance(auth, dict) or not hmac.compare_digest(str(auth.get('token', '')), token):
                return
            with guard:
                if chosen.is_set():
                    return
                conn.settimeout(None)
                conn.sendall(frame(dict(ok=True)))
                owner.append((conn, reader))
                keep = True
                chosen.set()
        except (OSError, ValueError):
            pass
        finally:
            if not keep:
                if reader is not None:
                    reader.close()
                conn.close()

    deadline = time.monotonic() + 10
    while not chosen.is_set() and time.monotonic() < deadline:
        try:
            conn, _ = listener.accept()
            threading.Thread(target=handshake, args=(conn,), daemon=True).start()
        except socket.timeout:
            pass
    listener.close()
    if not owner:
        return
    conn, reader = owner[0]
    state = Owner(conn, directory)
    try:
        while (request := read_frame(reader)) is not None:
            try:
                state.dispatch(request)
            except Exception as exc:
                state.reply(request.get('id'), error=state.error(exc))
    except (OSError, ValueError):
        pass
    finally:
        state.close()
        reader.close()


def bootstrap(directory):
    read_fd, write_fd = os.pipe()
    try:
        subprocess.Popen([sys.executable, __file__, 'serve', directory, str(write_fd)], pass_fds=(write_fd,), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    finally:
        os.close(write_fd)
    with os.fdopen(read_fd, 'rb') as pipe:
        ready = read_frame(pipe)
    if not ready:
        raise SystemExit('SQL helper did not start')
    print(json.dumps(ready), flush=True)


if __name__ == '__main__':
    if sys.argv[1] == 'serve':
        serve(sys.argv[2], int(sys.argv[3]))
    else:
        bootstrap(sys.argv[2])
